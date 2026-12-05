//! Prompt footer for session activity, hints, and status.

use opencode_plugin::abi::interact::{Event, Handled};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{
    self, Absolute, Changed, Click, Layout, Placement, PromptInput, SlotInput, Span, Width, Wrap,
};
use opencode_plugin::slot;
use unicode_width::UnicodeWidthStr;

use super::goal::{self, Goal, Goals};
use super::sidebar_context::{self, Last, Usage, money};
use super::{hidden, kept};

use crate::prelude::*;

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.prompt.footer", setup }
}

const ROOT: &str = "footer";

/// The setting the host answers with the `quiet-chrome` experiment.
const QUIET: &str = "experimental.quiet-chrome";
/// The context percent shows from here, in the warning role.
const NEAR: i64 = 80;
/// The context percent takes the error role from here.
const FULL: i64 = 95;
/// The ring filled by quarters, each one cell wide.
const RING: [char; 5] = ['○', '◔', '◑', '◕', '●'];
/// The Nerd Font circle slices (`md-circle_slice`): an empty ring, then eighths from 12 o'clock.
const SLICES: [char; 9] = [
    '\u{F0766}',
    '\u{F0A9E}',
    '\u{F0A9F}',
    '\u{F0AA0}',
    '\u{F0AA1}',
    '\u{F0AA2}',
    '\u{F0AA3}',
    '\u{F0AA4}',
    '\u{F0AA5}',
];
/// The setting that picks how the ring is drawn, as the host resolves it.
const RING_STYLE: &str = "session.context_ring";
/// The indicator keeps its cost from this terminal width.
const NARROW: u16 = 60;
/// The setting that shows the session's cost in the quiet footer.
const COST: &str = "session.footer_cost";
/// The indicator's node, whose hover shows its numbers in words.
const INDICATOR: &str = "indicator";
/// The section in the sidebar that shows the usage the indicator would repeat.
const CONTEXT: &str = "opencode.sidebar.context";

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let goals = Rc::new(Goals::default());
    goals.register(setup);
    let shown = goals.clone();
    let sidebars = Sidebars::default();
    let open = sidebars.clone();
    let hovered = Rc::new(Cell::new(false));
    let tip = hovered.clone();
    let footer: RefCell<Footer> = RefCell::default();
    let surface = Surface::new("footer", Place::Slot(Placement::append(slot::PROMPT_FOOTER)), move |cx| {
        const NONE: SlotInput = SlotInput { session_id: None, prompt: None, width: 0, height: 0 };
        let input = cx.input.slot.as_ref().unwrap_or(&NONE);
        footer.borrow_mut().render(cx.read, input, &cx.input.changed, &shown, &open, tip.get())
    })
    .mounts()
    .on({
        let waker = setup.waker();
        move |host, event| {
            match event {
                Event::Mount { mounted, slot: Some(SlotInput { session_id: Some(session), .. }), .. } => {
                    goals.mounted(host, session, *mounted);
                }
                Event::Hover { node, inside } if node == INDICATOR && hovered.replace(*inside) != *inside => {
                    if let Some(waker) = &waker {
                        waker.wake();
                    }
                }
                _ => {}
            }
            Handled::Pass
        }
    });
    setup.surface(surface);
    // Learns where the sidebar shows, so the quiet indicator does not repeat its numbers; it draws nothing.
    let waker = setup.waker();
    let probe = Surface::new("sidebar", Place::Slot(Placement::append(slot::SIDEBAR_CONTENT)), |cx| {
        match cx.input.changed.all {
            true => hidden(PROBE),
            false => kept(PROBE),
        }
    })
    .mounts()
    .on(move |host, event| {
        if let Event::Mount { mounted, slot: Some(SlotInput { session_id: Some(session), .. }), .. } = event {
            let mut sessions = sidebars.borrow_mut();
            match sessions.iter().position(|open| open == session) {
                Some(index) if !mounted => drop(sessions.swap_remove(index)),
                _ if *mounted => sessions.push(session.clone()),
                _ => {}
            }
            if let Some(waker) = waker.as_ref().filter(|_| host.setting(QUIET) == Some(serde_json::Value::Bool(true))) {
                waker.wake();
            }
        }
        Handled::Pass
    });
    setup.surface(probe);
    Ok(())
}

const PROBE: &str = "probe";

/// The sessions whose sidebar sections are mounted, once per mount.
type Sidebars = Rc<RefCell<Vec<String>>>;

/// What the footer last read and showed. One footer renders at a time: a prompt mounts it again when its input
/// changes, and drops the last one right after.
#[derive(Default)]
struct Footer {
    input: Option<SlotInput>,
    last: Option<Last>,
    printed: sidebar_context::Model,
    width: u16,
    hints: bool,
    shown: Option<Model>,
}

/// What the footer shows; it renders again only when this changes.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    prompt: PromptInput,
    width: u16,
    scripts: usize,
    subagents: usize,
    shells: usize,
    goal: Option<Rc<Goal>>,
    usage: sidebar_context::Model,
    keys: Keys,
    /// `prompt.hints`: whether the agent and command shortcuts show.
    hints: bool,
    /// The session pane owns the input; the hints read as disabled while a right pane has it.
    interactive: bool,
    /// The `quiet-chrome` experiment: the compact indicator, and the items parted by two spaces.
    quiet: bool,
    /// Quiet, the sidebar shows the session's usage, so the indicator keeps only its ring.
    sidebar: bool,
    /// Quiet, the user chose to see the session's cost beside the tokens.
    cost: bool,
    /// The pointer is on the indicator, which then says its numbers in words.
    hovered: bool,
    /// How the ring is drawn.
    glyphs: Glyphs,
}

/// The glyph set the ring is drawn with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Glyphs {
    #[default]
    Quarters,
    Slices,
}

impl Glyphs {
    fn read(read: &dyn abi::Read) -> Self {
        match read.setting(RING_STYLE).as_ref().and_then(serde_json::Value::as_str) {
            Some("slices") => Glyphs::Slices,
            _ => Glyphs::Quarters,
        }
    }

    /// The glyph for `percent`, rounded to the nearest step the set has.
    fn glyph(self, percent: i64) -> char {
        match self {
            Glyphs::Quarters => ring(percent),
            Glyphs::Slices => SLICES[((percent.clamp(0, 100) * 8 + 50) / 100) as usize],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Keys {
    child: Option<String>,
    agents: String,
    commands: Option<String>,
}

impl Footer {
    fn render(
        &mut self,
        read: &dyn abi::Read,
        input: &SlotInput,
        changed: &Changed,
        goals: &Goals,
        sidebars: &Sidebars,
        hovered: bool,
    ) -> Node {
        let same = |last: &SlotInput| last.session_id == input.session_id && last.prompt == input.prompt;
        let fresh = changed.all || !self.input.as_ref().is_some_and(same);
        if fresh {
            let input = SlotInput { width: 0, height: 0, ..input.clone() };
            *self = Footer { input: Some(input), width: read.info().size.0, ..Footer::default() };
        } else if changed.size {
            self.width = read.info().size.0;
        }
        if fresh || changed.local {
            self.hints = read.setting("prompt.hints").and_then(|value| value.as_bool()) != Some(false);
        }
        if let Some(session) = &input.session_id {
            let last = self.last.get_or_insert_with(|| Last::new(session));
            self.printed = last.update(read, changed, fresh);
        }
        // Quiet chrome is for a session; the home screen's footer stays as it is.
        let quiet = input.session_id.is_some() && read.setting(QUIET) == Some(serde_json::Value::Bool(true));
        let last = self.last.as_ref();
        let live = last.is_some_and(|last| last.scripts + last.running + last.shells > 0);
        let model = Model {
            prompt: input.prompt.unwrap_or(PromptInput { shell: false, show_details: true }),
            width: self.width,
            scripts: last.map_or(0, |last| last.scripts),
            subagents: last.map_or(0, |last| last.running),
            shells: last.map_or(0, |last| last.shells),
            goal: input.session_id.as_deref().and_then(|session| goals.goal(session)),
            usage: self.printed,
            // A key read costs, and the footer reads them with each change batch; the first child's only while one
            // runs.
            keys: Keys {
                child: live.then(|| read.shortcut("session.child.first")).flatten(),
                agents: read.shortcut("agent.cycle").unwrap_or_default(),
                commands: read.shortcut("command.palette.show"),
            },
            hints: self.hints,
            interactive: read.interactive(),
            quiet,
            sidebar: quiet
                && input.session_id.as_ref().is_some_and(|session| sidebars.borrow().contains(session))
                && read
                    .plugins()
                    .iter()
                    .any(|plugin| plugin.id == CONTEXT && plugin.status == abi::PluginStatus::Active),
            cost: quiet && read.setting(COST) == Some(serde_json::Value::Bool(true)),
            hovered: quiet && hovered,
            glyphs: Glyphs::read(read),
        };
        if !fresh && self.shown.as_ref() == Some(&model) {
            return kept(ROOT);
        }
        let node = view(&model, input.session_id.as_deref().unwrap_or_default());
        self.shown = Some(model);
        node.with_id(ROOT)
    }
}

fn view(model: &Model, session: &str) -> Node {
    let text = |spans: Vec<Span>| Node::text(spans).wrap(Wrap::None).layout(Layout::default().shrink(false));
    let root =
        |shrink: bool, children| Node::row(children).gap(2).layout(Layout::default().shrink(shrink).min_width(0));
    if model.prompt.shell {
        let label = if model.width < 44 { "shell" } else { "exit shell mode" };
        let hint = Node::text([Span::new("esc ").fg("text.base"), Span::new(label).fg("text.muted")])
            .layout(Layout::default().shrink(false));
        return root(false, vec![hint]);
    }
    let plural =
        |count: usize, what: &str| (count > 0).then(|| format!("{count} {what}{}", if count == 1 { "" } else { "s" }));
    let live: Vec<String> =
        [plural(model.scripts, "script"), plural(model.subagents, "subagent"), plural(model.shells, "shell")]
            .into_iter()
            .flatten()
            .collect();
    // Quiet, two spaces part the items, as the row's own gap does.
    let separator = if model.quiet { "  " } else { " · " };
    // Quiet, the palette hint keeps its place before the indicator does: the indicator gets the room the live items
    // and the hint leave. The live items keep theirs, and the hint goes only when it cannot fit beside them.
    // `prompt.hints` off hides both shortcut hints.
    let commands = model.keys.commands.as_ref().filter(|_| model.hints);
    let hint_width = commands.map_or(0, |key| format!("{key} commands").width());
    let live_width = model.keys.child.as_ref().map_or(0, |key| key.width() + 1) + live.join(separator).width();
    let budget = room(model.width).saturating_sub(if live_width > 0 { live_width + 2 } else { 0 });
    let hint_fits = commands.is_some() && hint_width <= budget;
    let usage_room = if hint_fits { budget.saturating_sub(hint_width + 2) } else { budget };
    let numbers: Vec<Span> = match (model.usage, model.quiet) {
        (None, _) => Vec::new(),
        (Some((usage, cost)), true) => {
            fitted_in(usage, cost, model.width, usage_room, model.sidebar, model.cost, model.glyphs)
        }
        (Some((usage, cost)), false) => {
            let parts: Vec<String> =
                [usage.map(format_usage), (cost > 0.0).then(|| money(cost))].into_iter().flatten().collect();
            vec![Span::new(parts.join(" · ")).fg("text.muted")]
        }
    };
    let printed: String = numbers.iter().map(|span| span.text.as_str()).collect();
    let (usage, shortcuts) = match printed.is_empty() {
        _ if model.quiet => (!printed.is_empty(), hint_fits),
        true => (false, model.hints && model.width >= 44),
        false => layout(
            i64::from(model.width) - 8,
            std::slice::from_ref(&printed),
            commands.map(|key| format!("{key} commands")).as_slice(),
        ),
    };
    let details = model.prompt.show_details;
    let hint = |key: &str, label: &str| match model.interactive {
        true => text(vec![Span::new(format!("{key} ")).fg("text.base"), Span::new(label).fg("text.muted")]),
        false => {
            let span = Span { dim: true, ..Span::new(format!("{key} {label}")).fg("text.action.primary.disabled") };
            text(vec![span])
        }
    };
    let busy = model.goal.is_some() || !live.is_empty() || !printed.is_empty();
    // Quiet, the agents hint shows where it shows without the experiment, and goes before the palette hint.
    let agents_width = format!("{} agents", model.keys.agents).width();
    let agents_fit = hint_fits && agents_width + 2 + hint_width <= budget;
    let mut children = Vec::new();
    let shrink = !busy || !(details && usage);
    if busy {
        let mut status = Vec::new();
        if !live.is_empty() {
            let mut spans: Vec<Span> =
                model.keys.child.iter().map(|key| Span::new(format!("{key} ")).fg("text.base")).collect();
            spans.push(Span::new(live.join(separator)));
            let tab = crate::composer::busy_tab(model.scripts, model.subagents, model.shells);
            status.push(
                text(spans)
                    .fg("text.muted")
                    .hover_fg("text.base")
                    .on_click(Click::command("session.child.first").input(tab)),
            );
        }
        if let Some(goal) = &model.goal {
            if !live.is_empty() {
                status.push(text(vec![Span::new(separator).fg("text.muted")]));
            }
            status.push(goal::status(session, goal));
        }
        let lead = if !live.is_empty() || model.goal.is_some() { separator } else { "" };
        if details && usage && model.quiet {
            if !lead.is_empty() {
                status.push(text(vec![Span::new(lead).fg("text.muted")]));
            }
            // A click floats the sidebar over the transcript; the key docks it.
            let toggle = Click::command("session.sidebar.toggle").input("float");
            let indicator = text(numbers).with_id(INDICATOR).hover_events();
            status.push(indicator.fg("text.muted").hover_fg("text.base").on_click(toggle));
            if let (true, Some((usage, cost))) = (model.hovered, model.usage) {
                status.push(tip(words(usage, cost)));
            }
        } else if details && usage {
            status.push(text(vec![Span::new(format!("{lead}{printed}")).fg("text.muted")]));
        }
        children.push(Node::row(status).layout(Layout::default().shrink(shrink).min_width(0)));
    } else if details && shortcuts && (!model.quiet || agents_fit) {
        children.push(hint(&model.keys.agents, "agents"));
    }
    if details && shortcuts && (commands.is_some() || !model.quiet) {
        children.push(hint(commands.map(String::as_str).unwrap_or_default(), "commands"));
    }
    root(busy && shrink, children)
}

/// How much the indicator shows: each level adds to the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    Ring,
    /// The percent, once the context nears full.
    Percent,
    Tokens,
    Cost,
}

/// The indicator in `room` cells: the cost goes first (and below [`NARROW`] columns), then the tokens, then the ring
/// and the percent, leaving nothing.
fn fitted_in(
    usage: Option<Usage>,
    cost: f64,
    width: u16,
    room: usize,
    sidebar: bool,
    show_cost: bool,
    glyphs: Glyphs,
) -> Vec<Span> {
    let fits = |spans: &Vec<Span>| spans.iter().map(|span| span.text.width()).sum::<usize>() <= room;
    let first = if sidebar {
        Detail::Ring
    } else if show_cost && width >= NARROW {
        Detail::Cost
    } else {
        Detail::Tokens
    };
    [Detail::Cost, Detail::Tokens, Detail::Percent, Detail::Ring]
        .into_iter()
        .filter(|detail| *detail <= first && (!sidebar || *detail == Detail::Ring))
        .map(|detail| indicator(usage, cost, detail, glyphs))
        .find(fits)
        .unwrap_or_default()
}

/// The cells the footer leaves the usage in a terminal `width` columns wide.
fn room(width: u16) -> usize {
    let width = (i64::from(width) - 8).max(0);
    (width - (width / 2).min(28)) as usize
}

/// The quiet usage up to `detail`: the ring, then `429k $3.1k`, with the percent before them once the context
/// nears full: `◕ 86% 172k $3.1k`. The spans without a role take the indicator's colour.
fn indicator(usage: Option<Usage>, cost: f64, detail: Detail, glyphs: Glyphs) -> Vec<Span> {
    let percent = usage.and_then(|usage| usage.percent);
    let ring = percent.map(|percent| Span::new(glyphs.glyph(percent).to_string()));
    let lead = percent
        .filter(|_| detail >= Detail::Percent)
        .and_then(|percent| Some(Span::new(format!("{percent}%")).fg(role(percent)?)));
    let tokens = usage.filter(|_| detail >= Detail::Tokens).map(|usage| compact(usage.tokens));
    let figures: Vec<String> =
        [tokens, (detail >= Detail::Cost && cost > 0.0).then(|| short_money(cost))].into_iter().flatten().collect();
    let figures = (!figures.is_empty()).then(|| Span::new(figures.join(" ")));
    let parts: Vec<Span> = [ring, lead, figures].into_iter().flatten().collect();
    let gaps = (0..parts.len()).map(|index| (index > 0).then(|| Span::new(" ")));
    gaps.zip(parts).flat_map(|(gap, part)| gap.into_iter().chain([part])).collect()
}

/// A cost in at most six characters, rounded to the unit it shows: `$4.31`, `$312`, `$3.1k`, `$120k`.
fn short_money(cost: f64) -> String {
    if (cost * 100.0).round() < 10_000.0 {
        return format!("${:.2}", (cost * 100.0).round() / 100.0);
    }
    if cost.round() < 1000.0 {
        return format!("${:.0}", cost.round());
    }
    if (cost / 100.0).round() < 1000.0 {
        return format!("${:.1}k", (cost / 100.0).round() / 10.0);
    }
    format!("${:.0}k", (cost / 1000.0).round())
}

/// What the indicator says on hover: the context and its window, then the session's exact cost.
fn words(usage: Option<Usage>, cost: f64) -> (String, Option<String>) {
    let context = match usage {
        Some(Usage { tokens, percent: Some(percent), window: Some(window) }) => {
            format!("{} of {} context ({percent}%)", compact(tokens), compact(window as f64))
        }
        Some(usage) => format!("{} context", compact(usage.tokens)),
        None => "No context yet".to_owned(),
    };
    (context, (cost > 0.0).then(|| format!("{} this session", money(cost))))
}

/// The hover's words over the indicator, drawn as the tab tooltip is, its right edge on the footer's.
fn tip((title, detail): (String, Option<String>)) -> Node {
    let width = title.width().max(detail.as_deref().map_or(0, UnicodeWidthStr::width)) + 2;
    let edge =
        |glyph: &str| Node::text([Span::new(glyph.repeat(width)).fg("background.raised.base").bg("background.base")]);
    let line = |text: String, role: &'static str| {
        let pad = width - 1 - text.width();
        Node::text([Span::new(format!(" {text}{}", " ".repeat(pad))).fg(role).bg("background.raised.base")])
    };
    let mut rows = vec![edge("▄"), line(title, "text.base")];
    rows.extend(detail.map(|detail| line(detail, "text.muted")));
    rows.push(edge("▀"));
    let height = rows.len() as i16;
    let place = Absolute { top: Some(-height), right: Some(0), z: 2000, ..Absolute::default() };
    Node::column(rows).layout(Layout {
        absolute: Some(place),
        width: Some(Width::Cells(width as u16)),
        ..Layout::default()
    })
}

/// The ring filled to the nearest quarter of `percent`.
fn ring(percent: i64) -> char {
    RING[((percent.clamp(0, 100) + 12) / 25) as usize]
}

/// The role of the context percent, `None` below [`NEAR`], where it does not show.
fn role(percent: i64) -> Option<&'static str> {
    match percent {
        FULL.. => Some("text.feedback.error.base"),
        NEAR.. => Some("text.feedback.warning.base"),
        _ => None,
    }
}

/// A token count in at most four digits and a unit: `800`, `4.5k`, `429k`, `1.2M`.
fn compact(tokens: f64) -> String {
    match tokens {
        999_500.0.. => format!("{:.1}M", tokens / 1_000_000.0),
        9_950.0.. => format!("{:.0}k", tokens / 1000.0),
        1000.0.. => format!("{:.1}k", tokens / 1000.0),
        _ => format!("{tokens:.0}"),
    }
}

fn format_usage(usage: Usage) -> String {
    let value = crate::routes::session::messages::compaction::number(usage.tokens);
    match usage.percent {
        Some(percent) => format!("{value} ({percent}%)"),
        None => value,
    }
}

fn layout(width: i64, usage: &[String], shortcuts: &[String]) -> (bool, bool) {
    let width = width.max(0);
    let usage = usage.join(" · ");
    let shortcuts = shortcuts.join(" · ");
    let available = (width - (width / 2).min(28)).max(0) as usize;
    let fits = |text: &str| text.width() <= available;
    if !usage.is_empty() && !shortcuts.is_empty() && fits(&format!("{usage} · {shortcuts}")) {
        return (true, true);
    }
    if !usage.is_empty() && fits(&usage) {
        return (true, false);
    }
    if usage.is_empty() && !shortcuts.is_empty() && fits(&shortcuts) {
        return (false, true);
    }
    (false, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_like_prompt_footer_layout() {
        let usage = ["12.3K (4%)".to_owned(), "$0.12".to_owned()];
        let commands = ["ctrl+p commands".to_owned()];
        assert_eq!(layout(92, &usage, &commands), (true, true));
        // 40 wide keeps 20: 20 left, enough for the usage only.
        assert_eq!(layout(40, &usage, &commands), (true, false));
        assert_eq!(layout(20, &usage, &commands), (false, false));
        assert_eq!(layout(40, &[], &commands), (false, true));
        assert_eq!(format_usage(Usage { tokens: 12_345.0, percent: Some(4), window: None }), "12.3K (4%)");
        assert_eq!(format_usage(Usage { tokens: 800.0, percent: None, window: None }), "800");
    }

    #[test]
    fn the_percent_shows_iff_the_context_nears_full() {
        for percent in 0..=150 {
            let usage = Some(Usage { tokens: 1000.0, percent: Some(percent), window: None });
            let spans = indicator(usage, 1.0, Detail::Cost, Glyphs::Quarters);
            let lead = spans.iter().find(|span| span.text == format!("{percent}%"));
            let error = lead.is_some_and(|span| span.fg == Some("text.feedback.error.base".into()));
            assert_eq!(lead.is_some(), percent >= NEAR, "{percent}");
            assert_eq!(error, percent >= FULL, "{percent}");
            // While the sidebar shows the numbers, the indicator repeats none of them.
            let ring: String = fitted_in(usage, 1.0, 200, 80, true, true, Glyphs::Quarters)
                .into_iter()
                .map(|span| span.text)
                .collect();
            assert_eq!(ring, super::ring(percent).to_string());
        }
    }

    #[test]
    fn the_indicator_fits_its_room_and_drops_the_cost_first() {
        for (percent, cost) in [(43, 3108.02), (86, 3140.1), (99, 0.0), (12, 123_456.78)] {
            let usage = Usage { tokens: 2000.0 * percent as f64, percent: Some(percent), window: None };
            for show in [false, true] {
                let mut wider = (false, false);
                for room in 0..=40 {
                    let spans = fitted_in(Some(usage), cost, 200, room, false, show, Glyphs::Quarters);
                    let text: String = spans.into_iter().map(|span| span.text).collect();
                    let shown = (text.contains(&compact(usage.tokens)), text.contains('$'));
                    assert!(text.width() <= room, "{room}: {text}");
                    assert!(shown.0 || !shown.1, "{room}: the cost went after the tokens: {text}");
                    assert!(show || !shown.1, "{room}: a cost not chosen: {text}");
                    assert!(shown.0 >= wider.0 && shown.1 >= wider.1, "{room}: more room shows less: {text}");
                    wider = shown;
                }
                let narrow: String = fitted_in(Some(usage), cost, NARROW - 1, 40, false, show, Glyphs::Quarters)
                    .into_iter()
                    .map(|span| span.text)
                    .collect();
                assert!(!narrow.contains('$'), "{narrow}");
            }
        }
    }

    #[test]
    fn the_ring_fills_with_the_context() {
        let steps: Vec<usize> =
            (-10..=110).map(|percent| RING.iter().position(|glyph| *glyph == ring(percent)).unwrap()).collect();
        assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!((ring(0), ring(100)), (RING[0], RING[4]));
        assert!(RING.iter().all(|glyph| glyph.to_string().width() == 1));
    }

    #[test]
    fn a_footer_cost_is_short_and_rounded_to_what_it_shows() {
        for step in 0..360 {
            let cost = 1.05_f64.powi(step) / 100.0;
            if cost > 1e6 {
                break;
            }
            let text = short_money(cost);
            let number = text.trim_start_matches('$');
            let (digits, scale) = number.strip_suffix('k').map_or((number, 1.0), |digits| (digits, 1000.0));
            let decimals = digits.split('.').nth(1).map_or(0, str::len) as i32;
            assert!(text.chars().count() <= 6, "{cost}: {text}");
            assert!((cost * 100.0).round() < 10_000.0 || decimals < 2, "cents from $100: {cost}: {text}");
            let half = 0.5 * scale / 10_f64.powi(decimals);
            assert!((digits.parse::<f64>().unwrap() * scale - cost).abs() <= half + 1e-9, "{cost}: {text}");
        }
    }
}
