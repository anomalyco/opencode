//! Agent, model, variant, and usage labels below the prompt.

use std::cell::Cell;
use std::sync::Arc;

use opencode_api::generated::{
    AgentInfo, CommandInfo, ConfigEntry, ConfigEntryDocumentInfoModel, ModelInfo, ModelRef, ProviderID, ProviderInfo,
};
use opencode_store::location::{Catalog as Read, Location};
use opencode_store::{Data, Parts, State, Task};
use opencode_tui_ui::theme::Theme;
use opentui::prelude::*;
use unicode_width::UnicodeWidthStr;

use super::editor::Mode;

const READS: [Read; 6] = [Read::Agent, Read::Model, Read::Provider, Read::Config, Read::Command, Read::Vcs];

#[derive(Debug, Default)]
pub struct Catalog {
    pub agents: Arc<[AgentInfo]>,
    pub models: Arc<[ModelInfo]>,
    pub providers: Arc<[ProviderInfo]>,
    /// Server commands, for `/name args` submits.
    pub commands: Arc<[CommandInfo]>,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub provider_id: String,
    pub model_id: String,
    pub variant: Option<String>,
}

impl Choice {
    pub fn model_ref(&self) -> ModelRef {
        ModelRef {
            id: self.model_id.clone(),
            provider_id: ProviderID(self.provider_id.clone()),
            variant: self.variant.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Selection {
    pub agent: AgentInfo,
    pub model: Option<Choice>,
}

pub fn sync(data: &Data, location: &Location) -> Vec<Task<()>> {
    READS.iter().map(|read| data.catalog_sync(*read, Some(location))).collect()
}

impl Catalog {
    /// What [`Catalog::read`] reads of a location.
    pub const READS: Parts = Parts::catalogs(&[Read::Agent, Read::Model, Read::Provider, Read::Command, Read::Vcs]);

    /// The same lists and branch as `other`. A list not read yet is a new empty one each time.
    pub fn same(&self, other: &Self) -> bool {
        fn same<T>(one: &Arc<[T]>, other: &Arc<[T]>) -> bool {
            Arc::ptr_eq(one, other) || one.is_empty() && other.is_empty()
        }
        same(&self.agents, &other.agents)
            && same(&self.models, &other.models)
            && same(&self.providers, &other.providers)
            && same(&self.commands, &other.commands)
            && self.branch == other.branch
    }

    /// The catalog of `location` once its agents and models are read (`promptDisplay` waits for
    /// both); the rest only label the selection.
    pub fn read(state: &State, location: &Location) -> Option<Self> {
        let data = state.location(Some(location))?;
        Some(Self {
            agents: data.agent.clone()?,
            models: data.model.clone()?,
            providers: data.provider.clone().unwrap_or_default(),
            commands: data.command.clone().unwrap_or_default(),
            branch: data.vcs.as_ref().and_then(|vcs| vcs.branch.current.clone()),
        })
    }

    pub fn available(&self, choice: &Choice) -> bool {
        self.info(&choice.provider_id, &choice.model_id).is_some()
    }

    fn info(&self, provider: &str, model: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|info| info.provider_id.as_str() == provider && info.id == model)
    }

    pub fn labels(&self, choice: Option<&Choice>) -> (String, String) {
        let Some(choice) = choice else { return (NO_PROVIDER.into(), "Connect a provider".into()) };
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.id.as_str() == choice.provider_id)
            .map_or_else(|| choice.provider_id.clone(), |provider| provider.name.clone());
        let model = self
            .info(&choice.provider_id, &choice.model_id)
            .map_or_else(|| format!("{} (unavailable)", choice.model_id), |info| info.name.clone());
        (model, provider)
    }

    pub fn is_free_label(&self, choice: Option<&Choice>, label: &str) -> bool {
        let Some(choice) = choice.filter(|choice| choice.provider_id == "opencode") else { return false };
        let Some(info) = self.info(&choice.provider_id, &choice.model_id) else { return false };
        info.name == label && crate::dialogs::model::is_free(info) && !ends_with_free_word(label)
    }

    pub fn color(&self, theme: &Theme, id: &str) -> Option<Color> {
        let visible: Vec<_> = self.agents.iter().filter(|agent| !agent.hidden).collect();
        let index = visible.iter().position(|agent| agent.id.as_str() == id);
        if let Some(color) =
            index.and_then(|index| visible[index].color.as_ref()).and_then(|color| Color::parse(color.as_str()))
        {
            return Some(color);
        }
        let step = 400;
        let mut colors: Vec<Color> = Vec::new();
        for scale in theme.categorical() {
            let color = scale.step(step);
            if !colors.contains(&color) {
                colors.push(color);
            }
        }
        (!colors.is_empty()).then(|| colors[index.unwrap_or(0) % colors.len()])
    }
}

/// The last config document that sets `model`.
pub(crate) fn configured(entries: &[ConfigEntry]) -> Option<Choice> {
    entries.iter().rev().find_map(|entry| match entry {
        ConfigEntry::Document(document) => match document.info.model.as_ref()? {
            ConfigEntryDocumentInfoModel::String(value) => {
                let (provider, model) = value.0.split_once('/')?;
                Some(Choice { provider_id: provider.to_owned(), model_id: model.to_owned(), variant: None })
            }
            ConfigEntryDocumentInfoModel::Object(value) => Some(Choice {
                provider_id: value.provider_id.clone(),
                model_id: value.model.clone(),
                variant: value.variant.clone(),
            }),
            ConfigEntryDocumentInfoModel::Unknown(_) => None,
        },
        _ => None,
    })
}

const NO_PROVIDER: &str = "No provider selected";

/// Matches `/\bfree$/i` on `label.trim()`.
fn ends_with_free_word(label: &str) -> bool {
    let trimmed = label.trim();
    let Some(prefix) = trimmed.len().checked_sub(4).and_then(|at| trimmed.get(..at)) else { return false };
    trimmed[prefix.len()..].eq_ignore_ascii_case("free")
        && !prefix.chars().next_back().is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub agent: Option<String>,
    pub auto: bool,
    pub model: String,
    pub provider: String,
    pub free: bool,
    pub variant: Option<String>,
    /// Remaining workspace allowance and its warning severity for the selected model.
    pub limit: Option<(String, bool)>,
}

pub struct Row {
    root: View,
    prefix: Text,
    model: Text,
    suffix: Text,
    unselected: Cell<bool>,
    /// The row's own width once laid out: beside the session tabs the prompt is narrower than the terminal.
    measured: Cell<Option<u16>>,
}

impl Row {
    pub fn new(app: &App) -> Self {
        let prefix = Text::new(app, "").wrap(WrapMode::None).shrink(0.0).visible(false);
        let model = Text::new(app, "")
            .truncate(true)
            .wrap(WrapMode::None)
            .shrink(1.0)
            .min_width(0)
            .mouse_pointer(MousePointer::POINTER)
            .visible(false);
        let suffix = Text::new(app, "").wrap(WrapMode::None).shrink(0.0).visible(false);
        let root = View::new(app)
            .row()
            .gap(1)
            .min_height(1)
            .min_width(0)
            .shrink(1.0)
            .child(&prefix)
            .child(&model)
            .child(&suffix);
        Self { root, prefix, model, suffix, unselected: Cell::new(false), measured: Cell::new(None) }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, theme: &Theme) {
        self.prefix.fg(theme.text.base);
        self.model.fg(theme.text.base);
        self.suffix.fg(theme.text.base);
    }

    pub fn on_model_click(&self, handler: impl FnMut(&mut Cx<'_>, &MouseEvent) + 'static) {
        self.model.on_mouse(handler);
    }

    pub fn is_unselected(&self) -> bool {
        self.unselected.get()
    }

    /// Records the width the row was laid out at; true when it changed.
    pub fn measure(&self, width: u16) -> bool {
        self.measured.replace(Some(width)) != Some(width)
    }

    pub fn set(&self, theme: &Theme, mode: Mode, display: &Display, highlight: Color, terminal_width: u16) {
        let (prefix, model, suffix): (Vec<Span>, Vec<Span>, Vec<Span>) = match mode {
            Mode::Shell => {
                (vec![display.agent.clone().unwrap_or_else(|| "Shell".into()).fg(highlight)], Vec::new(), Vec::new())
            }
            Mode::Normal if display.agent.is_none() => (Vec::new(), Vec::new(), Vec::new()),
            Mode::Normal => {
                let width = self.measured.get().map_or_else(
                    || usize::from(terminal_width).saturating_sub(if terminal_width < 44 { 9 } else { 13 }),
                    usize::from,
                );
                let layout = layout(width, terminal_width, display);
                let (mut prefix, mut model, mut suffix) = (Vec::new(), Vec::new(), Vec::new());
                if let Some(agent) = &layout.agent {
                    prefix.push(agent.clone().fg(highlight));
                }
                // Leave gaps transparent so the color underneath remains visible.
                let gap = || " ".fg(Color::TRANSPARENT);
                if layout.auto {
                    if !prefix.is_empty() {
                        prefix.push(gap());
                    }
                    prefix.push("auto".fg(theme.text.muted));
                }
                if !layout.model.is_empty() {
                    if layout.agent.is_some() {
                        prefix.extend([gap(), "·".fg(theme.text.muted)]);
                    }
                    model.push(layout.model.clone().fg(theme.text.base));
                    if !layout.provider.is_empty() {
                        model.extend([gap(), layout.provider.clone().fg(theme.text.muted)]);
                    }
                    if layout.free {
                        model.extend([gap(), "·".fg(theme.text.muted), gap(), "Free".fg(theme.text.muted)]);
                    }
                    if let Some(variant) = layout.variant {
                        suffix.extend([
                            "·".fg(theme.text.muted),
                            gap(),
                            variant.fg(theme.text.feedback.warning.base).bold(),
                        ]);
                    }
                    if let Some((limit, danger)) = layout.limit {
                        let color = if danger { theme.text.feedback.error.base } else { theme.text.muted };
                        // `root` already places one gap cell before `suffix`.
                        if !suffix.is_empty() {
                            suffix.push(gap());
                        }
                        suffix.extend([gap(), limit.fg(color)]);
                    }
                }
                (prefix, model, suffix)
            }
        };
        self.unselected.set(display.model == NO_PROVIDER);
        for (part, spans) in [(&self.prefix, prefix), (&self.model, model), (&self.suffix, suffix)] {
            part.visible(!spans.is_empty());
            part.set_text(spans);
        }
    }
}

fn layout(width: usize, terminal_width: u16, display: &Display) -> Display {
    let narrow = terminal_width < 44;
    let agent = if narrow { None } else { display.agent.clone() };
    let provider = if narrow { String::new() } else { display.provider.clone() };
    let free = !narrow && display.free;
    let full = Display { agent: agent.clone(), provider, free: false, ..display.clone() };
    let candidates = [
        Display { free, ..full.clone() },
        full.clone(),
        Display { auto: false, ..full.clone() },
        Display { auto: false, provider: String::new(), ..full },
    ];
    if let Some(fit) = candidates.into_iter().find(|candidate| flat(candidate).width() <= width) {
        return fit;
    }
    let prefix = agent.as_ref().map_or(0, |agent| format!("{agent} · ").width());
    let suffix = display.variant.as_ref().map_or(0, |variant| format!(" · {variant}").width())
        + display.limit.as_ref().map_or(0, |(limit, _)| format!("  {limit}").width());
    Display {
        agent,
        auto: false,
        model: truncate(&display.model, width.saturating_sub(prefix + suffix).max(9)),
        provider: String::new(),
        free: false,
        variant: display.variant.clone(),
        limit: display.limit.clone(),
    }
}

fn flat(layout: &Display) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(agent) = &layout.agent {
        parts.push(agent);
    }
    if layout.auto {
        parts.push("auto");
    }
    if !layout.model.is_empty() {
        if layout.agent.is_some() {
            parts.push("·");
        }
        parts.push(&layout.model);
    }
    if !layout.provider.is_empty() {
        parts.push(&layout.provider);
    }
    if layout.free {
        parts.push("·");
        parts.push("Free");
    }
    if let Some(variant) = &layout.variant {
        parts.push("·");
        parts.push(variant);
    }
    let mut text = parts.join(" ");
    if let Some((limit, _)) = &layout.limit {
        text.push_str(&format!("  {limit}"));
    }
    text
}

/// `Locale.truncateWidth(text, width)` with the trailing space before `…` dropped.
fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for character in text.chars() {
        if format!("{out}{character}").width() + 1 > width {
            break;
        }
        out.push(character);
    }
    format!("{}…", out.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(model: &str, provider: &str, variant: Option<&str>) -> Display {
        Display {
            agent: Some("Build".into()),
            auto: false,
            model: model.into(),
            provider: provider.into(),
            free: false,
            variant: variant.map(str::to_owned),
            limit: None,
        }
    }

    #[test]
    fn layout_drops_the_provider_before_it_truncates_the_model() {
        let full = display("Claude Sonnet", "OpenCode / Anthropic", Some("high"));
        assert_eq!(layout(80, 100, &full).provider, "OpenCode / Anthropic");
        // A provider name is shown whole or not at all, never cut at a " / " inside it.
        for width in 0..80 {
            let provider = layout(width, 100, &full).provider;
            assert!(provider.is_empty() || provider == "OpenCode / Anthropic", "{width}: {provider}");
        }
        assert_eq!(layout(30, 100, &full).provider, "");
        let narrow = layout(18, 100, &full);
        assert_eq!(narrow.model, "Claude S…");
        assert_eq!(layout(30, 40, &full).agent, None);
        // `auto` goes first.
        let auto = Display { auto: true, ..full };
        assert!(layout(80, 100, &auto).auto);
        let tight = layout(flat(&auto).width() - 1, 100, &auto);
        assert!(!tight.auto);
        assert_eq!(tight.provider, "OpenCode / Anthropic");
    }

    #[test]
    fn layout_keeps_the_limit_and_counts_it() {
        let full = Display {
            limit: Some(("$5 left".into(), false)),
            ..display("Claude Sonnet", "OpenCode / Anthropic", Some("high"))
        };
        assert_eq!(flat(&full), "Build · Claude Sonnet OpenCode / Anthropic · high  $5 left");
        // The provider goes before the limit does, and the model truncates around it.
        assert_eq!(layout(40, 100, &full).provider, "");
        let narrow = layout(30, 100, &full);
        assert_eq!(narrow.model, "Claude S…");
        assert_eq!(narrow.limit, full.limit);
    }

    #[test]
    fn layout_drops_free_before_auto_and_checks_word_boundary() {
        let free = Display { auto: true, free: true, ..display("Big Pickle", "OpenCode", None) };
        assert_eq!(flat(&free), "Build auto · Big Pickle OpenCode · Free");
        let tight = layout(flat(&free).width() - 1, 100, &free);
        assert!(!tight.free && tight.auto);
        assert!(!layout(80, 40, &free).free);
        assert!(ends_with_free_word("Iceman Free ") && ends_with_free_word("Big-free") && ends_with_free_word("FREE"));
        assert!(!ends_with_free_word("Carefree") && !ends_with_free_word("foo_free") && !ends_with_free_word("Big"));
    }
}
