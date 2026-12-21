//! Assistant footer, token usage, and throughput.

use opencode_api::generated::{
    ModelRef, SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantFinish,
};
use opencode_store::{MessageKey, Transcript};
use opencode_tui_ui::locale::{cache_hit_percent, duration, format_percent, titlecase};

use super::errors::StepError;
use super::list::{Context, Switch};

use crate::prelude::*;

pub struct Footer {
    root: View,
    error: StepError,
    line_box: View,
    line: Text,
    rendered: RefCell<String>,
}

impl Footer {
    pub fn new(cx: &Context<'_>) -> Self {
        let error = StepError::new(cx);
        let line = Text::new(cx.app, "").wrap(WrapMode::Word);
        let line_box = View::new(cx.app).padding_edge(Edge::Left, 3).child(&line);
        let root = View::new(cx.app).column().shrink(0.0).child(error.root()).child(&line_box);
        Self { root, error, line_box, line, rendered: RefCell::default() }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        self.error.restyle(cx);
        self.line.fg(cx.theme.text.base);
        self.rendered.take();
    }

    pub fn update(&self, cx: &Context<'_>, message: &SessionMessageAssistant) {
        let theme = cx.theme;
        let muted = Style::new().fg(theme.text.muted);
        let interrupted = message.error.as_ref().is_some_and(|error| error.message == "Step interrupted");
        self.error.update(cx, message);
        if cx.groups.quiet() && !cx.groups.revealed.get() {
            // In Quiet only an error, a retry or an interruption keeps the footer's row, which says no more than that;
            // with the work revealed it shows in full.
            let text = if interrupted { "Interrupted" } else { "" };
            if self.rendered.replace(text.to_owned()) != text {
                self.line.set_text(vec![Span::styled(text, muted)]);
            }
            self.line_box.margin_edge(Edge::Top, 0).visible(interrupted);
            return;
        }
        let index = cx.lookup.key(message.id.as_str()).and_then(|key| cx.lookup.position(key));
        let front = cx.state.transcript(cx.session).and_then(Transcript::front_start);
        let duration = turn_duration(cx.lookup.visible, message, index, cx.legacy, front);
        let width = cx.width;
        let agent = if message.error.is_some() { theme.text.muted } else { cx.agent_color(message.agent.as_str()) };
        let mut spans = vec![Span::styled(titlecase(message.agent.as_str()), Style::new().fg(agent))];
        if width >= 28 {
            spans.push(Span::styled(format!(" · {}", cx.model_name(&message.model)), muted));
        }
        if duration > 0.0 && !(28..36).contains(&width) {
            spans.push(Span::styled(format!(" · {}", self::duration(duration)), muted));
        }
        if cx.tps
            && let Some(value) = tokens_per_second(cx.lookup.visible, index, cx.legacy)
        {
            spans.push(Span::styled(format!(" · {value:.1} tok/s"), muted));
        }
        if interrupted {
            spans.push(Span::styled(" · interrupted", muted));
        }
        let rendered = format!("{agent:?}{spans:?}");
        if self.rendered.replace(rendered.clone()) != rendered {
            self.line.set_text(spans);
        }
        let spaced = message.retry.is_some() || (message.error.is_some() && !interrupted);
        self.line_box.margin_edge(Edge::Top, if spaced { 1 } else { 0 });
        // The turn is not over while background subagents it launched still work and will report
        // back, so the last reply's footer waits for them.
        // The last reply is the last visible message but the idle markers after it.
        let last = cx
            .lookup
            .visible
            .iter()
            .rev()
            .find(|visible| !matches!(visible, SessionMessageInfo::Idle(_)))
            .is_some_and(|visible| visible.id() == message.id.as_str());
        let waiting = last && {
            let family = crate::subagents::Family::read(cx.state, cx.session);
            family.agents_below(cx.state, cx.session.as_str()) > 0
        };
        self.line_box.visible(!waiting);
    }
}

pub struct TurnUsage(Rc<UsageInner>);

struct UsageInner {
    app: App,
    theme: Live,
    root: View,
    summary: Text,
    table: View,
    steps: RefCell<Vec<Step>>,
    expanded: Switch,
    hover: Cell<bool>,
    verbose: Cell<bool>,
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    finish: String,
    tools: Vec<(String, String)>,
    new_tokens: f64,
    cached: f64,
    cache_hit: String,
    total: f64,
    reuse_drop: Option<f64>,
}

/// The cache reads of a turn's last step and its model, to spot a cache bust in the next turn.
#[derive(Clone, Debug, PartialEq)]
pub struct CacheUsage {
    pub read: f64,
    pub model: ModelRef,
}

impl CacheUsage {
    pub fn of(message: &SessionMessageAssistant) -> Self {
        Self {
            read: message.tokens.as_ref().map_or(0.0, |tokens| tokens.cache.read as f64),
            model: message.model.clone(),
        }
    }
}

impl TurnUsage {
    pub fn new(cx: &Context<'_>) -> Self {
        let summary = Text::new(cx.app, "").fg(cx.theme.text.muted).wrap(WrapMode::None);
        let header = View::new(cx.app).row().child(&summary);
        let table = View::new(cx.app).column().visible(false);
        let root = View::new(cx.app).column().padding_edge(Edge::Left, 3).shrink(0.0).child(&header).child(&table);
        let inner = Rc::new(UsageInner {
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            root,
            summary,
            table,
            steps: RefCell::default(),
            expanded: cx.toggles.switch(),
            hover: Cell::new(false),
            verbose: Cell::new(false),
        });
        header.mouse_pointer(MousePointer::POINTER).on_click(bind!(inner, |inner, _, _| {
            inner.expanded.flip();
            inner.render();
        }));
        header.on_hover(bind!(inner, |inner, _, hovered| {
            inner.hover.set(hovered);
            inner.render();
        }));
        inner.render();
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn restyle(&self) {
        self.0.render();
    }

    pub fn update(&self, cx: &Context<'_>, messages: &[MessageKey], previous: Option<&CacheUsage>) {
        if let Some(first) = messages.first().and_then(|key| cx.message(*key)) {
            self.0.expanded.key(format!("usage {}", first.id()));
        }
        let mut previous = previous.cloned();
        let steps = messages
            .iter()
            .filter_map(|key| cx.assistant(*key))
            .filter_map(|message| {
                let tokens = message.tokens.as_ref()?;
                let total = total(message);
                if total == 0.0 {
                    return None;
                }
                let current = CacheUsage::of(message);
                let reuse_drop = cache_reuse_drop(previous.as_ref(), &current);
                previous = Some(current);
                Some(Step {
                    finish: match &message.finish {
                        Some(SessionMessageAssistantFinish::ToolCalls) => "tool-call".to_owned(),
                        Some(finish) => finish.as_str().to_owned(),
                        None => "unknown".to_owned(),
                    },
                    tools: if cx.verbose_tokens {
                        message
                            .content
                            .iter()
                            .filter_map(|item| match item {
                                SessionMessageAssistantContentItem::Tool(tool) => {
                                    Some((tool.name.clone(), tool_summary(tool)))
                                }
                                _ => None,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                    new_tokens: total - tokens.cache.read as f64,
                    cached: tokens.cache.read as f64,
                    cache_hit: cache_hit_percent(
                        tokens.input as f64,
                        tokens.cache.read as f64,
                        tokens.cache.write as f64,
                    )
                    .map_or_else(|| "—".to_owned(), format_percent),
                    total,
                    reuse_drop,
                })
            })
            .collect();
        if *self.0.steps.borrow() == steps && self.0.verbose.get() == cx.verbose_tokens {
            return;
        }
        self.0.verbose.set(cx.verbose_tokens);
        *self.0.steps.borrow_mut() = steps;
        self.0.render();
    }
}

impl UsageInner {
    fn render(&self) {
        let steps = self.steps.borrow();
        self.root.visible(!steps.is_empty());
        let theme = &self.theme.get();
        let latest = steps.last();
        let drops = steps.iter().filter(|step| step.reuse_drop.is_some()).count();
        // Keep the token label and counts plain to match the rendered spans.
        let latest_hit = latest
            .map(|step| step.cache_hit.as_str())
            .filter(|hit| !hit.is_empty() && *hit != "—")
            .map_or_else(String::new, |hit| format!(" ({hit})"));
        let mut spans = vec![
            Span::raw(if self.expanded.get() { "- " } else { "+ " }),
            Span::raw("Tokens"),
            Span::raw(format!(
                ": {} {} · latest: {} new · {} cached{latest_hit} · {} total",
                steps.len(),
                if steps.len() == 1 { "step" } else { "steps" },
                locale(latest.map_or(0.0, |step| step.new_tokens)),
                locale(latest.map_or(0.0, |step| step.cached)),
                locale(latest.map_or(0.0, |step| step.total)),
            )),
        ];
        if drops > 0 {
            spans.push(Span::styled(
                format!(" · ! {drops} likely cache {}", if drops == 1 { "bust" } else { "busts" }),
                Style::new().fg(theme.text.feedback.warning.base),
            ));
        }
        self.summary.fg(if self.hover.get() { theme.text.base } else { theme.text.muted }).set_text(spans);

        self.table.clear();
        self.table.visible(self.expanded.get());
        if !self.expanded.get() {
            return;
        }
        let width = |name: &str, value: &dyn Fn(&Step) -> String| {
            steps.iter().map(|step| value(step).chars().count()).max().unwrap_or(0).max(name.len())
        };
        let columns = (
            width("Step", &|step| step.finish.clone()),
            width("New", &|step| locale(step.new_tokens)),
            width("Cached", &|step| locale(step.cached)),
            width("Hit", &|step| step.cache_hit.clone()),
            width("Total", &|step| locale(step.total)),
        );
        let row = |app: &App| View::new(app).column().padding_edge(Edge::Left, 2);
        let header = format!(
            "{:<step$}{:>new$}  {:>cached$}  {:>hit$}  {:>total$}",
            "Step",
            "New",
            "Cached",
            "Hit",
            "Total",
            step = columns.0 + 2,
            new = columns.1,
            cached = columns.2,
            hit = columns.3,
            total = columns.4,
        );
        self.table.add(&row(&self.app).child(&Text::new(&self.app, header).fg(theme.text.muted).italic()));
        for step in steps.iter() {
            let line = row(&self.app);
            let fg = if self.verbose.get() && step.finish == "tool-call" { theme.text.base } else { theme.text.muted };
            line.add(&Text::new(
                &self.app,
                vec![
                    Span::styled(format!("{:<width$}", step.finish, width = columns.0 + 2), Style::new().fg(fg)),
                    Span::styled(
                        format!("{:>width$}", locale(step.new_tokens), width = columns.1),
                        Style::new().fg(fg),
                    ),
                    Span::styled(
                        format!(
                            "  {:>cached$}  {:>hit$}  {:>total$}",
                            locale(step.cached),
                            step.cache_hit,
                            locale(step.total),
                            cached = columns.2,
                            hit = columns.3,
                            total = columns.4,
                        ),
                        Style::new().fg(fg),
                    ),
                ],
            ));
            if !step.tools.is_empty() {
                let name_width = step.tools.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0) + 2;
                let tools = View::new(&self.app).column().padding_edge(Edge::Left, 2);
                for (name, summary) in &step.tools {
                    tools.add(
                        &View::new(&self.app)
                            .row()
                            .child(
                                &Text::new(&self.app, name.as_str())
                                    .width(name_width as u16)
                                    .shrink(0.0)
                                    .fg(theme.text.muted)
                                    .bold(),
                            )
                            .child(
                                &Text::new(&self.app, summary.as_str())
                                    .fg(theme.text.muted)
                                    .dim()
                                    .wrap(WrapMode::Word)
                                    .grow(1.0)
                                    .basis(Length::Auto)
                                    .min_width(0),
                            ),
                    );
                }
                line.add(&tools);
            }
            if let Some(drop) = step.reuse_drop {
                line.add(
                    &Text::new(
                        &self.app,
                        format!("! Likely cache bust: {} fewer cached tokens than the previous step", locale(drop)),
                    )
                    .fg(theme.text.feedback.warning.base),
                );
            }
            self.table.add(&line);
        }
    }
}

pub fn total(message: &SessionMessageAssistant) -> f64 {
    message.tokens.as_ref().map_or(0.0, |tokens| {
        (tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write) as f64
    })
}

pub fn cache_reuse_drop(previous: Option<&CacheUsage>, current: &CacheUsage) -> Option<f64> {
    let previous = previous?;
    if previous.model != current.model {
        return None;
    }
    let drop = previous.read - current.read;
    // OpenAI cache reads can move between one and two 1,024-token buckets without a material loss.
    if current.model.provider_id.as_str() == "openai" && (1024.0..=2048.0).contains(&drop) {
        return None;
    }
    (drop > 0.0).then_some(drop)
}

fn tool_summary(tool: &opencode_api::generated::SessionMessageAssistantTool) -> String {
    use opencode_api::generated::SessionMessageAssistantToolState as State;
    let input = match &tool.state {
        State::Streaming(state) => return state.input.clone(),
        State::Running(state) => &state.input,
        State::Completed(state) => &state.input,
        State::Error(state) => &state.input,
        State::Unknown(value) => match value.get("input") {
            Some(serde_json::Value::String(text)) => return text.clone(),
            Some(serde_json::Value::Object(map)) => {
                return summarize(&map.iter().map(|(k, v)| (k.as_str(), v)).collect::<Vec<_>>());
            }
            _ => return String::new(),
        },
    };
    summarize(&input.iter().map(|(k, v)| (k.as_str(), v)).collect::<Vec<_>>())
}

fn summarize(input: &[(&str, &serde_json::Value)]) -> String {
    let primary = ["command", "id", "pattern", "url", "query", "path", "description", "code"]
        .into_iter()
        .find(|key| input.iter().any(|(name, _)| name == key));
    let scalar = |value: &serde_json::Value| match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    };
    let mut parts = Vec::new();
    if let Some((_, value)) = input.iter().find(|(name, _)| Some(*name) == primary)
        && let Some(value) = scalar(value)
    {
        parts.push(value);
    }
    parts.extend(
        input
            .iter()
            .filter(|(name, _)| Some(*name) != primary)
            .filter_map(|(name, value)| scalar(value).map(|value| format!("{name}: {value}"))),
    );
    parts.retain(|part| !part.is_empty());
    parts.join("  ")
}

/// `SessionTurn.duration`: milliseconds from the prompt that started the turn until `message`
/// completed, or 0 while it runs. `front` is when the turn of the oldest messages started, once a
/// trim dropped its prompt.
pub fn turn_duration(
    messages: &[SessionMessageInfo],
    message: &SessionMessageAssistant,
    index: Option<usize>,
    legacy: bool,
    front: Option<f64>,
) -> f64 {
    let Some(completed) = message.time.completed else { return 0.0 };
    let end = index.unwrap_or(messages.len()).min(messages.len());
    let input = input_index(messages, end, legacy).and_then(|input| messages.get(input)).map(created);
    // The oldest turn is the one no idle marker precedes.
    let front = front.filter(|_| !messages[..end].iter().any(|item| matches!(item, SessionMessageInfo::Idle(_))));
    let start = input.into_iter().chain(front).reduce(f64::min).unwrap_or(message.time.created);
    (completed - start).max(0.0)
}

/// The fastest rate a step's first-token window is trusted to show. Providers can deliver tokens
/// they generated before their first output event, such as a buffered tool call, in one burst.
const MAX_DECODE_TOKENS_PER_SECOND: f64 = 3_000.0;

/// `SessionTurn.tokensPerSecond`: output and reasoning tokens per second while the provider streamed
/// them, across the turn's steps up to `message`, or none until every step has streamed. Each step
/// counts from its first streamed token. It counts from request dispatch instead when it was
/// recorded without one, reasoned out of view, or has more tokens than that window could decode.
pub fn tokens_per_second(messages: &[SessionMessageInfo], index: Option<usize>, legacy: bool) -> Option<f64> {
    let steps = turn_steps(messages, index, legacy);
    let durations: Vec<f64> = steps
        .iter()
        .filter_map(|step| {
            let streamed = step.time.streamed?;
            let request = (streamed - step.time.created).max(0.0);
            let Some(first) = step.time.first_token.filter(|_| !hidden_reasoning(step)) else { return Some(request) };
            let decode = (streamed - first).max(0.0);
            Some(if step_tokens(step) > decode / 1000.0 * MAX_DECODE_TOKENS_PER_SECOND { request } else { decode })
        })
        .collect();
    if steps.is_empty() || durations.len() != steps.len() {
        return None;
    }
    let output: f64 = steps.iter().map(|step| step_tokens(step)).sum();
    let total: f64 = durations.iter().sum();
    if output <= 0.0 || total <= 0.0 {
        return None;
    }
    Some(output / (total / 1000.0))
}

/// Whether the step streamed less reasoning text than one UTF-16 unit per reported reasoning token,
/// so the provider reasoned out of view (hidden or summarized thinking).
fn hidden_reasoning(step: &SessionMessageAssistant) -> bool {
    let reasoning = step.tokens.as_ref().map_or(0.0, |tokens| tokens.reasoning as f64);
    if reasoning <= 0.0 {
        return false;
    }
    let streamed: usize = step
        .content
        .iter()
        .filter_map(|part| match part {
            SessionMessageAssistantContentItem::Reasoning(part) => Some(part.text.encode_utf16().count()),
            _ => None,
        })
        .sum();
    (streamed as f64) < reasoning
}

fn step_tokens(step: &SessionMessageAssistant) -> f64 {
    step.tokens.as_ref().map_or(0.0, |tokens| (tokens.output + tokens.reasoning) as f64)
}

fn turn_steps(messages: &[SessionMessageInfo], index: Option<usize>, legacy: bool) -> Vec<&SessionMessageAssistant> {
    let end = index.map_or(messages.len(), |index| index + 1);
    let start = input_index(messages, end, legacy).map_or(0, |input| input + 1);
    messages[start.min(end)..end]
        .iter()
        .filter_map(|item| match item {
            SessionMessageInfo::Assistant(step) => Some(step),
            _ => None,
        })
        .collect()
}

/// The turn's prompt before `end`: the nearest input in legacy sessions, else the first input
/// after the previous idle marker.
fn input_index(messages: &[SessionMessageInfo], end: usize, legacy: bool) -> Option<usize> {
    let mut input = None;
    for index in (0..end.min(messages.len())).rev() {
        match &messages[index] {
            SessionMessageInfo::Idle(_) => return input,
            SessionMessageInfo::User(_) | SessionMessageInfo::Synthetic(_) => {
                if legacy {
                    return Some(index);
                }
                input = Some(index);
            }
            _ => {}
        }
    }
    input
}

fn created(message: &SessionMessageInfo) -> f64 {
    opencode_store::MessageExt::created(message)
}

pub fn locale(value: f64) -> String {
    let rounded = value.round() as i64;
    let digits = rounded.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if rounded < 0 { format!("-{grouped}") } else { grouped }
}
