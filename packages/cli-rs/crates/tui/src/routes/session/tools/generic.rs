//! Fallback view for unrecognized tools.

use opencode_tui_ui::tool_info::{ToolKind, call_summary, model_tool_chrome, model_tool_summary};

use super::dispatch::{ICON_WIDTH, Inline, InlineTool, Props, Status};
use crate::prelude::*;
use crate::routes::session::messages::list::{Context, Switch};
use opentui::input::strip_ansi_sequences;

pub struct Generic(Rc<Inner>);

struct Inner {
    app: App,
    root: View,
    inline: InlineTool,
    details: View,
    theme: Live,
    expanded: Switch,
    entries: RefCell<Option<Details>>,
}

/// The inputs as shown, and the output as the call returned it, stripped only to show it.
struct Details {
    inputs: Vec<(String, String)>,
    output: String,
    /// Whether anything is left of the output to show.
    shows_output: bool,
}

impl Generic {
    pub fn new(cx: &Context<'_>) -> Self {
        let inline = InlineTool::new(cx);
        let details = View::new(cx.app).column().padding_edge(Edge::Left, 3 + ICON_WIDTH).visible(false);
        let root = View::new(cx.app).column().shrink(0.0).child(inline.root()).child(&details);
        let inner = Rc::new(Inner {
            app: cx.app.clone(),
            root,
            inline,
            details,
            theme: cx.tui.live_theme(),
            expanded: cx.toggles.switch(),
            entries: RefCell::default(),
        });
        inner.inline.on_click(bind!(inner, |inner| {
            inner.expanded.flip();
            inner.paint();
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn restyle(&self, _cx: &Context<'_>) {
        self.0.inline.restyle();
        self.0.paint();
    }

    pub fn update(&self, cx: &Context<'_>, props: &Props<'_>) {
        let inner = &self.0;
        inner.expanded.key(format!("details {}", props.part.id));
        let inputs: Vec<(String, String)> = props
            .input
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::String(text) => text.clone(),
                    value => serde_json::to_string_pretty(value).unwrap_or_default(),
                };
                (key.clone(), value)
            })
            .collect();
        // A change to another part of the message updates this row too: an output that stayed is compared, not
        // copied and stripped again. No output yet shows as empty.
        let same = inner.entries.borrow().as_ref().is_some_and(|shown| {
            shown.inputs == inputs
                && (props.output_is(Some(&shown.output)) || shown.output.is_empty() && props.output_is(None))
        });
        if !same {
            let output = props.output().unwrap_or_default().into_owned();
            let shows_output = !shown_output(&output).is_empty();
            *inner.entries.borrow_mut() = Some(Details { inputs, output, shows_output });
            inner.paint();
        }
        let status = props.status();
        let tool = props.part.name.as_str();
        let details = inner.entries.borrow();
        let details = details.as_ref().expect("the details");
        let running = matches!(status, Status::Streaming | Status::Running);
        let kind = ToolKind::of(tool);
        let (icon, pending, text, complete) = if let Some((glyph, pending)) = model_tool_chrome(kind) {
            let raw_model = props.input.get("model").str();
            let find = |provider: &str, model: &str| cx.tui.local.find_model(cx.models, provider, model);
            let model = super::subagent::model_label(raw_model, find);
            let summary = model_tool_summary(kind, |k| props.input.get(k).value(), running, model.as_deref())
                .unwrap_or_else(|| call_summary(tool, props.input.iter()));
            let has_input = !details.inputs.is_empty();
            (
                if status == Status::Error { "✗" } else { glyph },
                pending,
                summary,
                has_input || status == Status::Completed,
            )
        } else {
            (
                if status == Status::Error { "✗" } else { "✓" },
                tool,
                call_summary(tool, props.input.iter()),
                status == Status::Completed,
            )
        };
        inner.inline.set(Inline {
            spinner: running,
            text,
            clickable: !details.inputs.is_empty() || details.shows_output,
            ..Inline::new(props, icon, pending, complete)
        });
    }
}

impl Inner {
    fn paint(&self) {
        self.details.clear();
        self.details.visible(self.expanded.get());
        if !self.expanded.get() {
            return;
        }
        let entries = self.entries.borrow();
        let Some(Details { inputs, output, .. }) = entries.as_ref() else { return };
        let output = shown_output(output);
        let theme = self.theme.get();
        let rows = inputs
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .chain((!output.is_empty()).then_some(("output", &*output)));
        for (key, value) in rows {
            self.details.add(
                &View::new(&self.app)
                    .row()
                    .child(&Text::new(&self.app, format!("{key}: ")).shrink(0.0).fg(theme.text.muted))
                    .child(&Text::new(&self.app, value).grow(1.0).fg(theme.text.base)),
            );
        }
    }
}

/// The output as the row shows it: [`strip_ansi_sequences`] copies only an output with escape sequences in it.
fn shown_output(output: &str) -> std::borrow::Cow<'_, str> {
    let output = output.trim();
    if output.contains(['\x1b', '\u{9b}', '\u{90}', '\u{98}', '\u{9d}', '\u{9e}', '\u{9f}']) {
        return strip_ansi_sequences(output).into();
    }
    output.into()
}
