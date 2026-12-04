//! Prompt footer for session activity, hints, and status.

use opencode_plugin::abi::interact::{Event, Handled};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{self, Changed, Click, Layout, Placement, PromptInput, SlotInput, Span, Wrap};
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
/// The section in the sidebar that shows the usage the indicator would repeat.
const CONTEXT: &str = "opencode.sidebar.context";

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let goals = Rc::new(Goals::default());
    goals.register(setup);
    let shown = goals.clone();
    let sidebars = Sidebars::default();
    let open = sidebars.clone();
    let footer: RefCell<Footer> = RefCell::default();
    let surface = Surface::new("footer", Place::Slot(Placement::append(slot::PROMPT_FOOTER)), move |cx| {
        const NONE: SlotInput = SlotInput { session_id: None, prompt: None, width: 0, height: 0 };
        let input = cx.input.slot.as_ref().unwrap_or(&NONE);
        footer.borrow_mut().render(cx.read, input, &cx.input.changed, &shown, &open)
    })
    .mounts()
    .on(move |host, event| {
        if let Event::Mount { mounted, slot: Some(SlotInput { session_id: Some(session), .. }), .. } = event {
            goals.mounted(host, session, *mounted);
        }
        Handled::Pass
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
    /// The session pane owns the input; the hints read as disabled while a right pane has it.
    interactive: bool,
    /// The `quiet-chrome` experiment: the compact usage, and the palette hint only before the first prompt.
    quiet: bool,
    /// The session has a user message.
    prompted: bool,
    /// Quiet, the sidebar shows the session's usage, so the indicator keeps only its ring.
    sidebar: bool,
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
    ) -> Node {
        let same = |last: &SlotInput| last.session_id == input.session_id && last.prompt == input.prompt;
        let fresh = changed.all || !self.input.as_ref().is_some_and(same);
        if fresh {
            let input = SlotInput { width: 0, height: 0, ..input.clone() };
            *self = Footer { input: Some(input), width: read.info().size.0, ..Footer::default() };
        } else if changed.size {
            self.width = read.info().size.0;
        }
        if let Some(session) = &input.session_id {
            let last = self.last.get_or_insert_with(|| Last::new(session));
            self.printed = last.update(read, changed, fresh);
        }
        let quiet = read.setting(QUIET) == Some(serde_json::Value::Bool(true));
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
            interactive: read.interactive(),
            quiet,
            prompted: last.is_some_and(|last| last.prompted),
            sidebar: quiet
                && input.session_id.as_ref().is_some_and(|session| sidebars.borrow().contains(session))
                && read
                    .plugins()
                    .iter()
                    .any(|plugin| plugin.id == CONTEXT && plugin.status == abi::PluginStatus::Active),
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
    let numbers: Vec<Span> = match (model.usage, model.quiet) {
        (None, _) => Vec::new(),
        (Some((usage, cost)), true) => indicator(usage, cost, !model.sidebar),
        (Some((usage, cost)), false) => {
            let parts: Vec<String> =
                [usage.map(format_usage), (cost > 0.0).then(|| money(cost))].into_iter().flatten().collect();
            vec![Span::new(parts.join(" · ")).fg("text.muted")]
        }
    };
    let printed: String = numbers.iter().map(|span| span.text.as_str()).collect();
    // Quiet, the palette key is new only before the first prompt.
    let commands = model.keys.commands.as_ref().filter(|_| !(model.quiet && model.prompted));
    let (usage, shortcuts) = match printed.is_empty() {
        true => (false, model.width >= 44),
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
    let mut children = Vec::new();
    let shrink = !busy || !(details && usage);
    if busy {
        let mut status = Vec::new();
        if !live.is_empty() {
            let mut spans: Vec<Span> =
                model.keys.child.iter().map(|key| Span::new(format!("{key} ")).fg("text.base")).collect();
            spans.push(Span::new(live.join(" · ")));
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
                status.push(text(vec![Span::new(" · ").fg("text.muted")]));
            }
            status.push(goal::status(session, goal));
        }
        let lead = if !live.is_empty() || model.goal.is_some() { " · " } else { "" };
        if details && usage && model.quiet {
            if !lead.is_empty() {
                status.push(text(vec![Span::new(lead).fg("text.muted")]));
            }
            let toggle = Click::command("session.sidebar.toggle");
            status.push(text(numbers).fg("text.muted").hover_fg("text.base").on_click(toggle));
        } else if details && usage {
            status.push(text(vec![Span::new(format!("{lead}{printed}")).fg("text.muted")]));
        }
        children.push(Node::row(status).layout(Layout::default().shrink(shrink).min_width(0)));
    } else if details && shortcuts && !model.quiet {
        children.push(hint(&model.keys.agents, "agents"));
    }
    if details && shortcuts && (commands.is_some() || !model.quiet) {
        children.push(hint(commands.map(String::as_str).unwrap_or_default(), "commands"));
    }
    root(busy && shrink, children)
}

/// The quiet usage: the ring, then `429k · $3,108.02`, with the percent before them once the context nears full:
/// `◕ 86% 172k · $3,140.10`. Without `numbers`, while the sidebar shows them, the ring alone. The spans without a
/// role take the indicator's colour.
fn indicator(usage: Option<Usage>, cost: f64, numbers: bool) -> Vec<Span> {
    let percent = usage.and_then(|usage| usage.percent);
    let mut parts: Vec<Span> = percent.map(|percent| Span::new(ring(percent).to_string())).into_iter().collect();
    if numbers {
        let lead = percent.and_then(|percent| Some(Span::new(format!("{percent}%")).fg(role(percent)?)));
        let figures: Vec<String> = [usage.map(|usage| compact(usage.tokens)), (cost > 0.0).then(|| money(cost))]
            .into_iter()
            .flatten()
            .collect();
        parts.extend(lead.into_iter().chain((!figures.is_empty()).then(|| Span::new(figures.join(" · ")))));
    }
    let gaps = (0..parts.len()).map(|index| (index > 0).then(|| Span::new(" ")));
    gaps.zip(parts).flat_map(|(gap, part)| gap.into_iter().chain([part])).collect()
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
        assert_eq!(format_usage(Usage { tokens: 12_345.0, percent: Some(4) }), "12.3K (4%)");
        assert_eq!(format_usage(Usage { tokens: 800.0, percent: None }), "800");
    }

    #[test]
    fn the_percent_shows_iff_the_context_nears_full() {
        for percent in 0..=150 {
            let usage = Some(Usage { tokens: 1000.0, percent: Some(percent) });
            let spans = indicator(usage, 1.0, true);
            let lead = spans.iter().find(|span| span.text == format!("{percent}%"));
            let error = lead.is_some_and(|span| span.fg == Some("text.feedback.error.base".into()));
            assert_eq!(lead.is_some(), percent >= NEAR, "{percent}");
            assert_eq!(error, percent >= FULL, "{percent}");
            // While the sidebar shows the numbers, the indicator repeats none of them.
            let ring: String = indicator(usage, 1.0, false).into_iter().map(|span| span.text).collect();
            assert_eq!(ring, super::ring(percent).to_string());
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
    fn a_compact_count_is_short_and_close() {
        for step in 0..300 {
            let tokens = (1.05_f64.powi(step) - 1.0).round();
            let text = compact(tokens);
            let (digits, unit) = text.split_at(text.trim_end_matches(['k', 'M']).len());
            let scale = match unit {
                "k" => 1e3,
                "M" => 1e6,
                _ => 1.0,
            };
            let precision = if digits.contains('.') { 0.05 } else { 0.5 } * scale;
            assert!(text.len() <= 5, "{tokens}: {text}");
            assert!((digits.parse::<f64>().unwrap() * scale - tokens).abs() <= precision, "{tokens}: {text}");
        }
    }
}
