//! Vertical session tab rail.

use opencode_store::Location;
use opencode_tui_ui::theme::tint;
use opentui::app::{AnimationTick, Tick};
use opentui::input::{MouseButton, MouseEvent, MouseEventKind};
use unicode_width::UnicodeWidthStr;

use super::marquee::{self, Marquee};
use super::model::{self, NEW_SESSION_TAB_TITLE, Tab};
use super::pulse::{self, Pulse};
use super::strip::{
    FADE_WIDTH, MarkerFade, draw_chars, fade, feedback, hold, hold_kitty_tick, indicator, paint_pulse,
    release_tab_spinner, spinner_fps, step, tab_spinner_cell, take_width,
};
use super::{Status, Unread};
use crate::frame::layout::SESSION_TABS_COMPACT_BREAKPOINT;
use crate::prelude::*;

const TOOLTIP_MAX_WIDTH: u16 = 54;
const TOOLTIP_HEIGHT: i32 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TooltipState {
    session: String,
    left: u16,
    top: u16,
    width: u16,
}

/// Floating tooltip beside the compact rail for the hovered tab.
pub struct Tooltip {
    tui: Weak<Tui>,
    state: Option<TooltipState>,
}

pub fn tooltip(app: &App, tui: Weak<Tui>) -> Custom<Tooltip> {
    Custom::new(app, Tooltip { tui, state: None }).absolute().height(TOOLTIP_HEIGHT as u16).z_index(2000).visible(false)
}

impl Component for Tooltip {
    fn paint(&self, painter: &mut Painter<'_>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let Some(state) = &self.state else { return };
        let width = painter.width();
        if width == 0 {
            return;
        }
        let tabs = tui.tabs.tabs(&tui);
        let Some(tab) = tabs.iter().find(|tab| tab.session_id == state.session) else { return };
        let (title, detail) = tui.data.read(|store| session_text(store, tab));
        let theme = tui.page();
        let background = theme.background.raised.base;
        let base = theme.background.base;
        let inner = (width as usize).saturating_sub(2);
        let title = opencode_tui_ui::locale::truncate_width(&title, inner);
        let detail: String = take_width(&detail, inner).collect();
        let cells = width as usize;
        painter.text(0, 0, &"▄".repeat(cells), Style::new().fg(background).bg(base));
        painter.fill(0, 1, width, 2, background);
        painter.text(1, 1, &title, Style::new().fg(theme.text.base));
        painter.text(1, 2, &detail, Style::new().fg(theme.text.muted));
        painter.text(0, 3, &"▀".repeat(cells), Style::new().fg(background).bg(base));
    }
}

pub struct Rail {
    tui: Weak<Tui>,
    hovered: Option<String>,
    hover_y: i32,
    close_hovered: bool,
    add_hovered: bool,
    search_hovered: bool,
    pressed: Option<String>,
    add_pressed: bool,
    search_pressed: bool,
    dragged: bool,
    preview: Option<(String, usize)>,
    scroll: Cell<usize>,
    /// The last painted rows, for hit tests: `(y, height, session)`; the add row is `None`.
    rows: RefCell<Vec<(i32, i32, Option<String>)>>,
    pulses: RefCell<HashMap<(String, u8), Pulse>>,
    fades: RefCell<HashMap<String, MarkerFade>>,
    spins: RefCell<HashMap<String, u64>>,
    /// The rail's ticks while a spinner shows and while a pulse moves.
    spin: RefCell<Option<AnimationTick>>,
    drawn: Rc<Cell<u64>>,
    kitty_tick: Rc<RefCell<Option<opencode_tui_ui::motion::ActivityTick>>>,
    sprites_claimed: Cell<bool>,
    pulse: RefCell<Option<AnimationTick>>,
    /// The hovered tab's scrolling title.
    marquee: Marquee,
    /// Per painted tab: its title and the cells it has while hovered, unbounded in compact mode, which shows none.
    titles: RefCell<HashMap<String, (String, usize)>>,
    /// The mode of the last paint: switching it ends the marquee.
    was_compact: Cell<Option<bool>>,
    /// The active tab and viewport last revealed, so wheel scrolling is not pulled back to the active tab.
    revealed: Cell<(Option<usize>, usize, i32, bool)>,
}

pub fn new(app: &App, tui: Weak<Tui>) -> Custom<Rail> {
    let rail = Custom::new(
        app,
        Rail {
            tui,
            hovered: None,
            hover_y: 0,
            close_hovered: false,
            add_hovered: false,
            search_hovered: false,
            pressed: None,
            add_pressed: false,
            search_pressed: false,
            dragged: false,
            preview: None,
            scroll: Cell::new(0),
            rows: RefCell::default(),
            pulses: RefCell::default(),
            fades: RefCell::default(),
            spins: RefCell::default(),
            spin: RefCell::default(),
            drawn: Rc::new(Cell::new(0)),
            kitty_tick: Rc::default(),
            sprites_claimed: Cell::new(false),
            pulse: RefCell::default(),
            marquee: Marquee::default(),
            titles: RefCell::default(),
            was_compact: Cell::new(None),
            revealed: Cell::new((None, 0, 0, false)),
        },
    )
    .shrink(0.0)
    .height(Length::Percent(100.0))
    .visible(false);
    // Runs before `Rail::mouse`, so it may read the component.
    let hover = rail.clone();
    rail.on_mouse(move |_, event| {
        if event.kind == MouseEventKind::Moved {
            let rect = hover.element().rect();
            let y = i32::from(event.y) - rect.screen_y.floor() as i32;
            let clickable = hover.with(|rail| {
                let compact = rail.compact(rect.width as u32);
                rail.row_at(compact, y).is_some() || (compact && y == 1)
            });
            hover.mouse_pointer(opencode_tui_ui::click_pointer(clickable));
        }
    })
}

pub fn leave(app: &App, rail: &Custom<Rail>, tooltip: &Custom<Tooltip>) {
    rail.update(|rail| {
        rail.marquee.reset(app);
        rail.hovered = None;
        rail.close_hovered = false;
        rail.add_hovered = false;
        rail.search_hovered = false;
    });
    set_tooltip(tooltip, None);
}

/// Drops the pulses and spinners while the rail is hidden, as its tabs unmount. Its ticks park while it is hidden,
/// and its next paint keeps or drops them.
pub fn forget(app: &App, rail: &Custom<Rail>, tooltip: &Custom<Tooltip>) {
    rail.update(|rail| {
        rail.pulses.borrow_mut().clear();
        rail.fades.borrow_mut().clear();
        rail.spins.borrow_mut().clear();
        let old = rail.kitty_tick.borrow_mut().take();
        drop(old);
        if let Some(tui) = rail.tui.upgrade() {
            release_tab_spinner(&tui, &rail.sprites_claimed);
        }
        rail.marquee.reset(app);
        rail.hovered = None;
        rail.scroll.set(0);
        rail.was_compact.set(None);
        rail.revealed.set((None, 0, 0, false));
    });
    set_tooltip(tooltip, None);
}

pub fn sync_tooltip(tui: &Tui) {
    let rail_width = tui.frame.rail_width(tui);
    let compact = rail_width > 0 && rail_width < SESSION_TABS_COMPACT_BREAKPOINT;
    let switched = tui.frame.rail.with(|rail| rail.was_compact.get().is_some_and(|was| was != compact));
    if switched {
        tui.frame.rail.update(|rail| {
            rail.marquee.reset(&tui.app);
            rail.hovered = None;
        });
    }
    let next = tui.frame.rail.with(|rail| rail.tooltip_state(tui));
    set_tooltip(&tui.frame.rail_tooltip, next);
}

pub fn fading(rail: &Custom<Rail>, now: std::time::Instant) -> bool {
    rail.with(|rail| rail.fades.borrow().values().any(|marker| marker.moving(now)))
}

pub fn observe(rail: &Custom<Rail>, tui: &Tui) {
    rail.with(|rail| super::strip::observe_markers(&rail.fades, tui));
}

/// What one tab shows, before it is drawn.
struct Item {
    tab: Tab,
    status: Status,
    title: String,
    detail: String,
    selected: bool,
    glows: bool,
}

impl Rail {
    fn compact(&self, width: u32) -> bool {
        width < u32::from(SESSION_TABS_COMPACT_BREAKPOINT)
    }

    fn stride(&self, compact: bool) -> i32 {
        if compact { 2 } else { 3 }
    }

    /// The first tab row: below the top padding, and in compact mode below the search control and the list's
    /// own padding.
    fn top(&self, compact: bool) -> i32 {
        if compact { 3 } else { 1 }
    }

    fn ordered_tabs(&self, tui: &Tui) -> Vec<Tab> {
        let tabs = tui.tabs.tabs(tui);
        match &self.preview {
            Some((session, index)) => model::reorder(&tabs, session, *index).unwrap_or_else(|| tabs.to_vec()),
            None => tabs.to_vec(),
        }
    }

    fn viewport_top(&self, compact: bool) -> i32 {
        if compact { 2 } else { 1 }
    }

    fn viewport(&self, height: i32, compact: bool) -> i32 {
        (height - self.viewport_top(compact)).max(0)
    }

    fn clamp_scroll(&self, scroll: i32, height: i32, count: usize, compact: bool) -> usize {
        let viewport = self.viewport(height, compact);
        if viewport == 0 {
            return 0;
        }
        let content = count as i32 * self.stride(compact) + if compact { 3 } else { 1 };
        scroll.clamp(0, (content - viewport).max(0)) as usize
    }

    fn reveal_scroll(
        &self,
        scroll: i32,
        height: i32,
        count: usize,
        compact: bool,
        new_tab: bool,
        active_index: Option<usize>,
    ) -> usize {
        let mut scroll = self.clamp_scroll(scroll, height, count, compact) as i32;
        let viewport = self.viewport(height, compact);
        if viewport > 0
            && let Some(index) = active_index
        {
            let row = index as i32 * self.stride(compact);
            let rows = if compact {
                3
            } else if new_tab {
                1
            } else {
                2
            };
            if row < scroll {
                scroll = row;
            } else if row + rows > scroll + viewport {
                scroll = (row + rows - viewport).max(0);
            }
        }
        self.clamp_scroll(scroll, height, count, compact)
    }

    fn items(&self, tui: &Tui) -> Vec<Item> {
        let tabs = self.ordered_tabs(tui);
        let active = if tui.tabs.new_tab() { None } else { tui.tabs.current(tui) };
        let statuses: Vec<Status> = tabs.iter().map(|tab| tui.tabs.status(tui, &tab.session_id)).collect();
        tui.data.read(|state| {
            tabs.into_iter()
                .zip(statuses)
                .map(|(tab, status)| {
                    let (title, detail) = session_text(state, &tab);
                    let selected = active.as_deref() == Some(tab.session_id.as_str());
                    let glows = status.attention.is_some() || (!selected && !status.busy && status.unread.is_some());
                    Item { tab, status, title, detail, selected, glows }
                })
                .collect()
        })
    }

    /// `onMouseOver` of the tab under the pointer, or `onMouseOut` of the one it left.
    fn hover_marquee(&self, app: &App, tui: &Tui, session: Option<&str>) {
        match session.and_then(|session| self.titles.borrow().get(session).cloned().map(|title| (session, title))) {
            Some((session, (title, width))) => {
                let animations = opencode_tui_ui::motion::enabled(tui.config().info.animations);
                self.marquee.enter(app, session, &title, width, animations);
            }
            None => {
                if let Some(left) = &self.hovered {
                    self.marquee.leave(app, left);
                }
            }
        }
    }

    fn row_at(&self, compact: bool, y: i32) -> Option<Option<String>> {
        if y < self.viewport_top(compact) {
            return None;
        }
        self.rows
            .borrow()
            .iter()
            .find(|(top, height, _)| y >= *top && y < top + height)
            .map(|(_, _, session)| session.clone())
    }

    fn tooltip_state(&self, tui: &Tui) -> Option<TooltipState> {
        let rail_width = tui.frame.rail_width(tui);
        if rail_width == 0 || !self.compact(u32::from(rail_width)) || self.pressed.is_some() || self.dragged {
            return None;
        }
        let session = self.hovered.as_ref()?;
        if !tui.tabs.tabs(tui).iter().any(|tab| tab.session_id == *session) {
            return None;
        }
        let (screen_width, screen_height) = tui.app.size();
        let width = TOOLTIP_MAX_WIDTH.min(screen_width.saturating_sub(rail_width));
        if width == 0 {
            return None;
        }
        let rail_y = tui.frame.rail.element().rect().screen_y.floor() as i32;
        let top = ((self.hover_y - 1).min(i32::from(screen_height) - TOOLTIP_HEIGHT) - rail_y).max(0) as u16;
        Some(TooltipState { session: session.clone(), left: rail_width, top, width })
    }

    fn apply_tooltip(&self, tui: &Tui) {
        set_tooltip(&tui.frame.rail_tooltip, self.tooltip_state(tui));
    }

    fn hover(&mut self, app: &App, tui: &Tui, compact: bool, y: i32, screen_y: i32, on_close: bool) {
        let row = self.row_at(compact, y);
        self.search_hovered = compact && y == 1;
        let hovered = row.clone().flatten();
        if hovered.is_some() {
            self.hover_y = screen_y;
        }
        if hovered != self.hovered {
            self.hover_marquee(app, tui, hovered.as_deref());
        }
        self.hovered = hovered;
        self.add_hovered = row.as_ref().is_some_and(Option::is_none);
        self.close_hovered = self.hovered.is_some() && on_close;
        self.apply_tooltip(tui);
    }
}

fn set_tooltip(tooltip: &Custom<Tooltip>, next: Option<TooltipState>) {
    if tooltip.with(|tooltip| tooltip.state == next) {
        return;
    }
    match &next {
        Some(state) => {
            tooltip.position(Edge::Left, state.left).position(Edge::Top, state.top).width(state.width).visible(true);
        }
        None => {
            tooltip.visible(false);
        }
    }
    tooltip.update(|tooltip| tooltip.state = next);
}

fn session_text(state: &opencode_store::State, tab: &Tab) -> (String, String) {
    let session = state.session(&tab.session_id);
    let title = session
        .and_then(|session| session.title.clone())
        .or_else(|| tab.title.clone())
        .unwrap_or_else(|| "Untitled session".to_owned());
    let detail = session.map_or_else(String::new, |session| {
        let location = Location::from(&session.location);
        let data = state.location(Some(&location));
        let project = state.project(&session.project_id);
        let directory = session.location.directory.0.as_str();
        let canonical = project.map_or(directory, |project| project.canonical.as_str());
        let name = if canonical == "/" {
            crate::dialogs::session_list::basename(directory).to_owned()
        } else {
            project
                .and_then(|project| project.name.clone())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| crate::dialogs::session_list::basename(canonical).to_owned())
        };
        let vcs = data.and_then(|data| data.vcs.as_ref());
        let worktree = data
            .and_then(|data| data.info.as_ref())
            .is_some_and(|info| info.project.directory != info.project.canonical);
        model::detail(
            &name,
            vcs.and_then(|vcs| vcs.branch.current.as_deref()),
            vcs.and_then(|vcs| vcs.branch.default.as_deref()),
            worktree,
        )
    });
    (title, detail)
}

impl Drop for Rail {
    fn drop(&mut self) {
        let old = self.kitty_tick.borrow_mut().take();
        drop(old);
        if let Some(tui) = self.tui.upgrade() {
            release_tab_spinner(&tui, &self.sprites_claimed);
        }
    }
}

impl Component for Rail {
    fn paint(&self, painter: &mut Painter<'_>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let theme = tui.page();
        let width = painter.width();
        let height = painter.height() as i32;
        let compact = self.compact(width);
        let animations = opencode_tui_ui::motion::enabled(tui.config().info.animations);
        let numbers = matches!(tui.config().tabs.indicators, opencode_local::cli_config::TabsIndicators::Numbers);
        let background = theme.background.raised.base;
        let selected_bg = theme.background.action.primary.selected;
        let hovered_bg = theme.background.raised.high;
        let unread_color = theme.accent().step(200);
        let active_number = theme.interactive().step(200);
        let idle_number = tint(theme.text.formfield.base, background, 0.55);
        let blend = |color: Color| tint(background, color, f64::from(color.a) / 255.0);
        let highlight = blend(hovered_bg);
        painter.fill(0, 0, width, height as u32, background);

        let items = self.items(&tui);
        let new_tab = tui.tabs.new_tab();
        let marquee_session = self.marquee.active();
        if self.was_compact.replace(Some(compact)).is_some_and(|was| was != compact)
            || marquee_session.as_ref().is_some_and(|active| !items.iter().any(|item| item.tab.session_id == *active))
        {
            self.marquee.reset(&tui.app);
        }
        let marquee_session = self.marquee.active();
        let stride = self.stride(compact);
        let top = self.top(compact);
        let active_index = if new_tab { Some(items.len()) } else { items.iter().position(|item| item.selected) };
        let revealed = (active_index, items.len(), self.viewport(height, compact), compact);
        let scroll = if self.revealed.replace(revealed) != revealed {
            self.reveal_scroll(self.scroll.get() as i32, height, items.len(), compact, new_tab, active_index)
        } else {
            self.clamp_scroll(self.scroll.get() as i32, height, items.len(), compact)
        };
        self.scroll.set(scroll);
        let offset = top - scroll as i32;
        let number_width = items.len().to_string().len().max(2);
        let prefix = number_width + 1;
        let highlighted = |session: Option<&str>| {
            session.is_some_and(|session| {
                items.iter().any(|item| item.tab.session_id == session && item.selected)
                    || self.hovered.as_deref() == Some(session)
                    || (self.dragged && self.pressed.as_deref() == Some(session))
            })
        };
        let add_highlighted = new_tab || self.add_hovered;
        let mut rows = Vec::new();
        let mut pulses = self.pulses.borrow_mut();
        let mut markers = self.fades.borrow_mut();
        let mut spins = self.spins.borrow_mut();
        self.drawn.set(tui.app.frame_number());
        let mut spinning = Vec::new();
        let mut used_kitty = false;
        let now = tui.app.now();

        let mut titles = HashMap::new();
        for (index, item) in items.iter().enumerate() {
            let y = offset + index as i32 * stride;
            let session = item.tab.session_id.as_str();
            // `hoveredTitleWidth`; compact mode enters with `Infinity`, so nothing scrolls there.
            let hovered_width = (width as usize).saturating_sub(prefix + 1).max(1).saturating_sub(1).max(1);
            titles.insert(session.to_owned(), (item.title.clone(), if compact { usize::MAX } else { hovered_width }));
            let hovered = self.hovered.as_deref() == Some(session);
            let dragged = self.dragged && self.pressed.as_deref() == Some(session);
            let status = item.status;
            let tab_bg = if item.selected && !compact {
                selected_bg
            } else if (compact && item.selected) || hovered || dragged {
                hovered_bg
            } else {
                background
            };
            let pulse_bg = blend(tab_bg);
            let feedback = feedback(&status, &theme);
            let glow_hue = feedback.unwrap_or(unread_color);
            let glow_level = if item.selected && status.attention.is_some() { 0.7 } else { 1.0 };
            let foreground = if hovered || item.selected { theme.text.base } else { theme.text.muted };
            let runs = status.runs();
            let number_glow = f64::from(u8::from(
                status.attention.is_some() || status.unread == Some(Unread::Error) || status.complete(),
            ));
            let number = {
                let base = if hovered && !item.selected {
                    foreground
                } else {
                    tint(idle_number, tint(theme.text.base, pulse_bg, 0.25), f64::from(u8::from(item.selected)))
                };
                let color = feedback.unwrap_or_else(|| tint(base, glow_hue, number_glow));
                if runs { active_number } else { color }
            };
            let label = (index + 1).to_string();
            let unread_glyph = feedback.unwrap_or(unread_color);
            let marker = markers.entry(session.to_owned()).or_insert_with(|| MarkerFade::new(&status, unread_glyph));
            marker.set(&status, unread_glyph, animations, now);
            let faded = marker.color(&status, pulse_bg, theme.text.base, now);
            // `TabIndicator` mounts a `<spinner>` while the tab runs with animations on and no numbers.
            let spinner = runs && animations && !numbers;
            let step = if spinner { *spins.entry(session.to_owned()).or_insert(0) } else { 0 };
            if spinner {
                spinning.push(session.to_owned());
            }
            let glyph_text = |idle: &str| {
                let (glyph, unread) = indicator(&status, &label, idle, numbers, animations, faded.is_some(), step);
                (glyph.to_owned(), unread)
            };
            let unread = glyph_text("").1;
            rows.push((y, if compact { 1 } else { 2 }, Some(session.to_owned())));
            if compact {
                if highlighted(Some(session)) {
                    let above = if highlighted(
                        index
                            .checked_sub(1)
                            .and_then(|before| items.get(before))
                            .map(|item| item.tab.session_id.as_str()),
                    ) {
                        highlight
                    } else {
                        background
                    };
                    let next = if index + 1 == items.len() {
                        add_highlighted
                    } else {
                        highlighted(items.get(index + 1).map(|item| item.tab.session_id.as_str()))
                    };
                    painter.text(0, y - 1, &"▄".repeat(width as usize), Style::new().fg(pulse_bg).bg(above));
                    painter.text(
                        0,
                        y + 1,
                        &"▀".repeat(width as usize),
                        Style::new().fg(pulse_bg).bg(if next { highlight } else { background }),
                    );
                }
                painter.fill(0, y, width, 1, pulse_bg);
                let idle = item.title.trim_start().chars().next().map_or("U".to_owned(), String::from);
                let (glyph, _) = glyph_text(&idle);
                let color = if item.selected {
                    theme.text.base
                } else if numbers {
                    number
                } else if unread {
                    unread_glyph
                } else if let Some(color) = faded {
                    color
                } else {
                    feedback.unwrap_or(if runs { active_number } else { foreground })
                };
                let kitty_cell = if !numbers && status.attention.is_none() && status.runs() {
                    let spinner_ink = if item.selected {
                        theme.text.base
                    } else if unread {
                        unread_glyph
                    } else {
                        feedback.unwrap_or(active_number)
                    };
                    tab_spinner_cell(&tui, animations, spinner_ink, pulse_bg, &self.sprites_claimed)
                } else {
                    None
                };
                if let Some((cell, fg)) = kitty_cell {
                    used_kitty = true;
                    painter.text((width as i32 - 1) / 2, y, cell, Style::new().fg(fg));
                } else {
                    let mut style = Style::new().fg(color);
                    if item.selected {
                        style = style.bold();
                    }
                    painter.text((width as i32 - glyph.width() as i32) / 2, y, &glyph, style);
                }
                continue;
            }

            let input = |glow: bool| pulse::Input {
                active: runs,
                prompt_pulse: status.prompt_pulse,
                complete: status.complete() && status.attention.is_none(),
                glow,
            };
            let mut voice = |slot: u8, input: pulse::Input| {
                pulses
                    .entry((session.to_owned(), slot))
                    .and_modify(|pulse| {
                        pulse.set_enabled(animations);
                        pulse.set(input);
                    })
                    .or_insert_with(|| Pulse::mount(animations, input))
                    .clone()
            };
            let colors = |color: Color, glow: Color, flash: Color, completion: Color, glow_tail: usize, bg: Color| {
                pulse::Colors { background: bg, color, glow, flash, completion, glow_tail, flash_tail: Some(8) }
            };
            let previous = index.checked_sub(1).and_then(|before| items.get(before));
            let previous_status = previous.map_or_else(Status::default, |item| item.status);
            let previous_glows = previous.is_some_and(|item| item.glows);
            let previous_hue = super::strip::feedback(&previous_status, &theme).unwrap_or(unread_color);
            let previous_level = if previous.is_some_and(|item| item.selected) && previous_status.attention.is_some() {
                0.7
            } else {
                1.0
            };
            let lower = colors(
                tint(background, theme.text.base, 0.05),
                tint(background, glow_hue, 0.12 * glow_level),
                tint(background, theme.text.base, 0.22),
                tint(background, glow_hue, 0.12 * glow_level),
                8,
                background,
            );
            let upper = colors(
                tint(background, theme.text.base, 0.04),
                tint(background, previous_hue, 0.1 * previous_level),
                tint(background, theme.text.base, 0.18),
                tint(background, previous_hue, 0.1 * previous_level),
                5,
                background,
            );
            let inner = voice(0, input(item.glows));
            let outer = voice(
                1,
                pulse::Input {
                    active: previous_status.runs(),
                    prompt_pulse: previous_status.prompt_pulse,
                    complete: previous_status.complete() && previous_status.attention.is_none(),
                    glow: previous_glows,
                },
            );
            paint_cells(painter, y - 1, pulse::paint(&inner, &lower, Some((&outer, &upper, true)), width as usize));
            if index + 1 == items.len() {
                let below = colors(
                    tint(background, theme.text.base, 0.04),
                    tint(background, glow_hue, 0.1 * glow_level),
                    tint(background, theme.text.base, 0.18),
                    tint(background, glow_hue, 0.1 * glow_level),
                    8,
                    background,
                );
                let quiet = colors(
                    tint(background, theme.text.base, 0.006),
                    background,
                    tint(background, theme.text.base, 0.18),
                    background,
                    5,
                    background,
                );
                let inner = voice(2, input(item.glows));
                let outer = voice(3, pulse::Input::default());
                paint_cells(
                    painter,
                    y + 2,
                    pulse::paint(&inner, &below, Some((&outer, &quiet, false)), width as usize),
                );
            }

            painter.fill(0, y, width, 2, pulse_bg);
            let glow_color = tint(pulse_bg, glow_hue, 0.45 * glow_level);
            let title_pulse = voice(4, input(item.glows));
            let title_colors = pulse::Colors {
                flash_tail: Some(8),
                ..colors(
                    tint(pulse_bg, theme.text.base, 0.25),
                    glow_color,
                    tint(pulse_bg, theme.text.base, 0.7),
                    glow_color,
                    pulse::GLOW_TAIL,
                    pulse_bg,
                )
            };
            paint_cells(painter, y, pulse::paint(&title_pulse, &title_colors, None, width as usize));
            let sweep = title_pulse.level(width as usize);
            let number = if sweep == 0.0 { number } else { tint(number, theme.text.base, 0.35 * sweep) };
            let (glyph, _) = glyph_text("");
            // The full rail's `TabIndicator` takes no `selected`, so a selected tab's marker fades too.
            let indicator_color = if numbers {
                number
            } else if let Some(color) = faded {
                color
            } else if item.selected {
                number
            } else if unread {
                unread_glyph
            } else {
                number
            };
            let kitty_cell = if !numbers && status.attention.is_none() && status.runs() {
                let spinner_ink = if !item.selected && unread { unread_glyph } else { active_number };
                tab_spinner_cell(&tui, animations, spinner_ink, pulse_bg, &self.sprites_claimed)
            } else {
                None
            };
            if let Some((cell, fg)) = kitty_cell {
                used_kitty = true;
                painter.text(number_width as i32 - 1, y, cell, Style::new().fg(fg));
            } else {
                let mut style = Style::new().fg(indicator_color);
                if item.selected {
                    style = style.bold();
                }
                painter.text(number_width as i32 - glyph.width() as i32, y, &glyph, style);
            }
            let resting = (width as usize).saturating_sub(prefix + 1).max(1);
            let title_width = if hovered { resting.saturating_sub(1).max(1) } else { resting };
            let scrolling = marquee_session.as_deref() == Some(session);
            let parts = if scrolling {
                marquee::text_parts(&item.title, title_width, self.marquee.offset())
            } else {
                take_width(&item.title, title_width).map(|character| (character, false)).collect()
            };
            let visible: Vec<char> = parts.iter().map(|(character, _)| *character).collect();
            let leading = if scrolling { self.marquee.leading(now) } else { 0.0 };
            let fades = marquee::overflows(&item.title, title_width) && title_width > FADE_WIDTH;
            let length = visible.len();
            let glow_text = f64::from(u8::from(item.glows));
            draw_chars(painter, prefix as i32, y, visible, |character| {
                let color = if glow_text == 0.0 {
                    foreground
                } else {
                    tint(
                        foreground,
                        glow_color,
                        0.12 * pulse::unread_glow_intensity(1 + number_width + character, width as usize) * glow_text,
                    )
                };
                let color = if fades { fade(color, pulse_bg, character, length, leading) } else { color };
                let color = if parts[character].1 { tint(color, pulse_bg, 0.55) } else { color };
                let style = Style::new().fg(color);
                if item.selected { style.bold() } else { style }
            });
            if hovered {
                let color = if self.close_hovered { theme.text.base } else { theme.text.muted };
                painter.text(width as i32 - 2, y, "✕", Style::new().fg(color));
            }

            let detail_glow = tint(pulse_bg, glow_hue, 0.25 * glow_level);
            let detail_pulse = voice(5, input(item.glows));
            let detail_colors = colors(
                tint(pulse_bg, theme.text.base, 0.13),
                detail_glow,
                tint(pulse_bg, theme.text.base, 0.42),
                detail_glow,
                10,
                pulse_bg,
            );
            paint_cells(painter, y + 1, pulse::paint(&detail_pulse, &detail_colors, None, width as usize));
            let detail_color = tint(theme.text.muted, pulse_bg, 0.35);
            let visible: Vec<char> = take_width(&item.detail, title_width).collect();
            let fades = item.detail.width() > title_width && title_width > FADE_WIDTH;
            let length = visible.len();
            draw_chars(painter, prefix as i32, y + 1, visible, |character| {
                Style::new().fg(if fades { fade(detail_color, pulse_bg, character, length, 0.0) } else { detail_color })
            });
        }
        // A tab's `TabPulse`s unmount with it, the edge below with the last tab, and all of them in compact mode.
        let last = items.last().map(|item| item.tab.session_id.as_str());
        pulses.retain(|(session, slot), _| {
            !compact
                && items.iter().any(|item| item.tab.session_id == *session)
                && (!matches!(slot, 2 | 3) || last == Some(session.as_str()))
        });
        spins.retain(|session, _| spinning.contains(session));
        let (live, spin) = (pulses.values().any(Pulse::live), !spins.is_empty());
        drop((pulses, spins));
        // Both tick only while the rail is drawn. The compact rail has no pulses: its spinners tick 12.5 frames a
        // second. The clock shares the full rail's frames: 20 a second while a tab runs.
        if !used_kitty {
            release_tab_spinner(&tui, &self.sprites_claimed);
        }
        let kitty_active = used_kitty && spin;
        hold_kitty_tick(&tui, kitty_active, &self.drawn, &self.kitty_tick);
        hold(&self.spin, spin && !kitty_active, || {
            tui.frame.rail.on_animation_tick(
                spinner_fps(),
                bind!(tui.weak(), |tui, _, tick: Tick| {
                    tui.frame.rail.with(|rail| step(&rail.spins, tick.ticks));
                }),
            )
        });
        hold(&self.pulse, live, || {
            tui.frame.rail.on_animation_tick(
                super::pulse::FPS,
                bind!(tui.weak(), |tui, _, tick: Tick| {
                    let rail = &tui.frame.rail;
                    rail.update(|rail| {
                        rail.pulses.borrow_mut().values_mut().for_each(|pulse| pulse.advance(tick.elapsed))
                    });
                }),
            )
        });
        markers.retain(|session, _| items.iter().any(|item| item.tab.session_id == *session));
        if markers.values().any(|marker| marker.moving(now)) {
            crate::frame::wake_markers(&tui);
        }
        drop(markers);

        let y = offset + items.len() as i32 * stride;
        let bg = if new_tab && !compact {
            selected_bg
        } else if self.add_hovered || (compact && new_tab) {
            hovered_bg
        } else {
            background
        };
        if compact && add_highlighted {
            let above =
                if highlighted(items.last().map(|item| item.tab.session_id.as_str())) { highlight } else { background };
            painter.text(0, y - 1, &"▄".repeat(width as usize), Style::new().fg(highlight).bg(above));
            painter.text(0, y + 1, &"▀".repeat(width as usize), Style::new().fg(highlight).bg(background));
        }
        painter.fill(0, y, width, 1, blend(bg));
        let strong = new_tab || self.add_hovered;
        let style = |color: Color| {
            let style = Style::new().fg(color);
            if new_tab { style.bold() } else { style }
        };
        if compact {
            painter.text((width as i32 - 1) / 2, y, "+", style(if strong { theme.text.base } else { idle_number }));
        } else {
            painter.text(1, y, "+", style(if strong { theme.text.base } else { idle_number }));
            painter.text(3, y, NEW_SESSION_TAB_TITLE, style(if strong { theme.text.base } else { theme.text.muted }));
            if new_tab && self.add_hovered {
                painter.text(width as i32 - 2, y, "×", Style::new().fg(theme.text.muted));
            }
        }
        rows.push((y, 1, None));
        // Paint the fixed top rows after the list so scrolled tabs never bleed into the header or padding.
        if compact {
            let below = items
                .get(self.scroll.get() / stride as usize)
                .map_or(add_highlighted, |item| highlighted(Some(&item.tab.session_id)));
            let control = if self.search_hovered { hovered_bg } else { background };
            painter.text(
                0,
                0,
                &"▄".repeat(width as usize),
                Style::new().fg(if self.search_hovered { highlight } else { background }).bg(background),
            );
            painter.fill(0, 1, width, 1, control);
            painter.text((width as i32 - 1) / 2, 1, "⌕", Style::new().fg(theme.text.action.secondary.base));
            let glyph = if self.search_hovered {
                "▀"
            } else if below {
                "▄"
            } else {
                " "
            };
            let bg = if self.search_hovered && below { highlight } else { background };
            painter.text(0, 2, &glyph.repeat(width as usize), Style::new().fg(highlight).bg(bg));
        } else {
            painter.fill(0, 0, width, 1, background);
        }
        *self.rows.borrow_mut() = rows;
        *self.titles.borrow_mut() = titles;
    }

    fn mouse(&mut self, cx: &mut Cx<'_>, event: &MouseEvent, local: (i32, i32)) -> bool {
        let Some(tui) = self.tui.upgrade() else { return false };
        let (x, y) = local;
        let width = tui.frame.rail_width(&tui);
        let compact = self.compact(u32::from(width));
        let on_close = x == i32::from(width) - 2;
        let defer = |cx: &mut Cx<'_>, run: Box<dyn FnOnce(&Tui)>| {
            cx.defer(bind!(self.tui, |tui, _| run(&tui)));
        };
        match event.kind {
            MouseEventKind::Moved => {
                self.hover(cx.app(), &tui, compact, y, i32::from(event.y), on_close);
                crate::frame::pointer::seen(&tui, event);
                true
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let step = if matches!(event.kind, MouseEventKind::ScrollUp) { -1 } else { 1 };
                let previous = self.scroll.get();
                let height = tui.frame.rail.element().rect().height.floor() as i32;
                let count = tui.tabs.tabs(&tui).len();
                let next = self.clamp_scroll(previous as i32 + step, height, count, compact);
                let delta = next as i32 - previous as i32;
                if delta == 0 {
                    return false;
                }
                self.scroll.set(next);
                for (top, _, _) in self.rows.borrow_mut().iter_mut() {
                    *top -= delta;
                }
                self.hover(cx.app(), &tui, compact, y, i32::from(event.y), on_close);
                crate::frame::pointer::seen(&tui, event);
                true
            }
            MouseEventKind::Down(MouseButton::Middle) => {
                let Some(Some(session)) = self.row_at(compact, y) else { return false };
                defer(cx, Box::new(move |tui| super::close(tui, Some(&session))));
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let row = self.row_at(compact, y);
                self.dragged = false;
                self.search_pressed = compact && y == 1;
                self.add_pressed = row.as_ref().is_some_and(Option::is_none);
                self.pressed = row.flatten();
                if self.pressed.is_some() {
                    self.hover_marquee(cx.app(), &tui, self.pressed.as_deref());
                    self.hovered = self.pressed.clone();
                }
                self.apply_tooltip(&tui);
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(source) = self.pressed.clone() else { return false };
                self.dragged = true;
                let count = tui.tabs.tabs(&tui).len();
                let stride = self.stride(compact);
                let index = (y - self.top(compact) + self.scroll.get() as i32).div_euclid(stride);
                let target = index.clamp(0, count.saturating_sub(1) as i32) as usize;
                let from = tui.tabs.tabs(&tui).iter().position(|tab| tab.session_id == source);
                if from != Some(target) {
                    self.preview = Some((source, target));
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if std::mem::take(&mut self.search_pressed) && compact && y == 1 {
                    defer(cx, Box::new(crate::dialogs::session_list::show));
                    return true;
                }
                if std::mem::take(&mut self.add_pressed)
                    && self.row_at(compact, y).as_ref().is_some_and(Option::is_none)
                {
                    let close = !compact && on_close && tui.tabs.new_tab();
                    defer(
                        cx,
                        Box::new(move |tui| {
                            if close {
                                super::close(tui, None);
                            } else if !tui.tabs.new_tab() {
                                super::add(tui);
                            }
                        }),
                    );
                    return true;
                }
                let Some(source) = self.pressed.take() else { return false };
                let dragged = std::mem::take(&mut self.dragged);
                let preview = self.preview.take();
                self.apply_tooltip(&tui);
                let closing = !dragged && !compact && on_close && self.hovered.as_deref() == Some(source.as_str());
                defer(
                    cx,
                    Box::new(move |tui| {
                        if closing {
                            super::close(tui, Some(&source));
                            return;
                        }
                        if let Some((session, index)) = preview.filter(|(session, _)| *session == source) {
                            super::reorder(tui, &session, index);
                        }
                        super::select(tui, &source);
                    }),
                );
                true
            }
            _ => false,
        }
    }
}

fn paint_cells(painter: &mut Painter<'_>, y: i32, cells: Option<Vec<(Option<char>, Color, Color)>>) {
    paint_pulse(painter, 0, y, cells);
}
