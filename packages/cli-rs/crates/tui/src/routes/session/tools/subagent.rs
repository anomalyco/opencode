//! Subagent tool status and navigation.

use opencode_api::generated::ModelInfo;
use opencode_store::SessionStatus;
use opencode_tui_ui::tool_info::{SubagentInput, titlecase};

use super::dispatch::{Inline, InlineTool, Props, Status};
use crate::prelude::*;
use crate::routes::session::messages::list::Context;

pub struct Subagent {
    inline: InlineTool,
    session: Rc<RefCell<Option<String>>>,
}

impl Subagent {
    pub fn new(cx: &Context<'_>) -> Self {
        let inline = InlineTool::new(cx);
        let session: Rc<RefCell<Option<String>>> = Rc::default();
        let tui: Weak<Tui> = cx.tui.weak();
        let target = session.clone();
        inline.on_click(move || {
            let Some(id) = target.borrow().clone() else { return };
            let Some(tui) = tui.upgrade() else { return };
            tui.app.defer(bind!(tui, |tui, _| tui.navigate(Route::Session { id: SessionID(id) })));
        });
        Self { inline, session }
    }

    pub fn root(&self) -> &View {
        self.inline.root()
    }

    pub fn restyle(&self, _cx: &Context<'_>) {
        self.inline.restyle();
    }

    pub fn update(&self, cx: &Context<'_>, props: &Props<'_>) {
        let status = props.status();
        let text = |key: &str| props.metadata.get(key).and_then(Value::as_str);
        let input = SubagentInput(props.input);
        let continued = input.session_id().str();
        let session = text("sessionID")
            .or(text("sessionId"))
            .or(continued.filter(|_| status != Status::Error))
            .map(str::to_owned);
        let continuation = continued.is_some_and(|id| !id.is_empty());
        let running = status == Status::Running
            || session.as_deref().is_some_and(|id| {
                !id.is_empty() && cx.state.status(&SessionID(id.to_owned())) == SessionStatus::Running
            });
        let description = input.description().str();
        let agent = input.agent().str().or(input.subagent_type().str()).unwrap_or("General");
        let title =
            if continuation { "Continue subagent".to_owned() } else { format!("{} Subagent", titlecase(agent)) };
        let find = |provider: &str, model: &str| cx.tui.local.find_model(cx.models, provider, model);
        let model = model_label(input.model().str(), find).map(|model| format!(" · {model}")).unwrap_or_default();
        let cost = session
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| cx.state.cost(id))
            .filter(|cost| cost.is_finite() && *cost > 0.0)
            .map(|cost| format!(" · {}", crate::plugins::sidebar_context::money(cost)))
            .unwrap_or_default();
        let icon = match (running, continuation, status) {
            (true, _, _) => "│",
            (_, true, _) => "↳",
            (_, _, Status::Completed) => "✓",
            _ => "│",
        };
        let inline =
            Inline::new(props, icon, "Delegating…", description.is_some_and(|description| !description.is_empty()));
        self.inline.set(Inline {
            spinner: running,
            text: format!("{title} — {}{model}{cost}", description.unwrap_or("Subagent")),
            // `running` hides the error while the child still works.
            error: inline.error.clone().filter(|_| !running),
            clickable: true,
            ..inline
        });
        *self.session.borrow_mut() = session.filter(|id| !id.is_empty());
    }
}

/// `find` looks a model up by provider and ID.
pub fn model_label<'m>(value: Option<&str>, find: impl FnOnce(&str, &str) -> Option<&'m ModelInfo>) -> Option<String> {
    let value = value.filter(|value| !value.is_empty())?;
    let (reference, variant) = match value.split_once('#') {
        Some((reference, rest)) => (reference, rest.split('#').next()),
        None => (value, None),
    };
    let (provider, model) = reference.split_once('/').unwrap_or(("", reference));
    let name = find(provider, model).map_or(reference, |item| item.name.as_str());
    Some(match variant.filter(|variant| !variant.is_empty()) {
        Some(variant) => format!("{name} ({variant})"),
        None => name.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::model_label;

    #[test]
    fn model_labels_match_subagent_model_label() {
        assert_eq!(model_label(None, |_, _| None), None);
        assert_eq!(model_label(Some(""), |_, _| None), None);
        assert_eq!(model_label(Some("anthropic/claude#high"), |_, _| None).as_deref(), Some("anthropic/claude (high)"));
        assert_eq!(model_label(Some("gpt"), |_, _| None).as_deref(), Some("gpt"));
    }
}
