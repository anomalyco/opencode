//! Workspace usage limits and account status.

use opencode_api::generated::{
    ModelInfo, ProviderInfo, UsageLimitsBudget, UsageLimitsBudgetCoverage, UsageLimitsBudgetPer,
    UsageLimitsBudgetScope, UsageLimitsGoogle, UsageLimitsInfo,
};
use opencode_api::js::locale_compare;
use opencode_ui::dialog::{DIALOG_LIST_INSET, DialogCx, layout};
use opencode_ui::select::Select;
use opencode_util::time::{self, Zone};

use crate::local::Local;
use crate::prelude::*;

/// One limit on a model (`ModelLimit`).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelLimit {
    pub budget: UsageLimitsBudget,
    pub spent: f64,
    pub left: f64,
}

/// What a model has left (`ModelUsage`): the limit closest to running out sets it.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelUsage {
    pub left: f64,
    pub reached: bool,
    pub resets_at: f64,
    /// Every limit on the model, the one that sets `left` first.
    pub limits: Vec<ModelLimit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Plenty,
    Low,
    Out,
    Reached,
}

pub fn served_by_console(provider: Option<&ProviderInfo>) -> bool {
    provider.is_some_and(|provider| {
        provider.integration_id.as_ref().is_some_and(|id| id.0 == "opencode") && provider.id.0 != "opencode-go"
    })
}

pub fn model_usage(info: &UsageLimitsInfo, model: &ModelInfo, provider: Option<&ProviderInfo>) -> Option<ModelUsage> {
    if crate::dialogs::model::is_free(model) {
        return None;
    }
    let limit = |budget: &UsageLimitsBudget, spent: f64| ModelLimit {
        budget: budget.clone(),
        spent,
        left: (budget.limit - spent).max(0.0),
    };
    let mut limits: Vec<ModelLimit> = info
        .budgets
        .iter()
        .filter_map(|budget| {
            if matches!(budget.coverage, UsageLimitsBudgetCoverage::All) {
                return served_by_console(provider).then(|| limit(budget, budget.spent));
            }
            let entry = budget
                .models
                .iter()
                .find(|item| item.provider_id.0 == model.provider_id.0 && item.model_id == model.id)?;
            let spent = if matches!(budget.per, UsageLimitsBudgetPer::Model) {
                entry.spent.unwrap_or(0.0)
            } else {
                budget.spent
            };
            Some(limit(budget, spent))
        })
        .collect();
    limits.sort_by(|a, b| a.left.total_cmp(&b.left));
    let binding = limits.first()?;
    Some(ModelUsage {
        left: binding.left,
        reached: limits.iter().any(|item| item.spent >= item.budget.limit),
        resets_at: limits.iter().map(|item| item.budget.resets_at).fold(f64::INFINITY, f64::min),
        limits,
    })
}

pub fn level(usage: &ModelUsage, model: &ModelInfo) -> Level {
    if usage.reached || usage.left <= 0.0 {
        return Level::Reached;
    }
    let request = model.limit.context as f64 / 1_000_000.0 * model.cost.first().map_or(0.0, |cost| cost.input);
    if usage.left < request {
        return Level::Out;
    }
    if usage.left < request * 3.0 {
        return Level::Low;
    }
    Level::Plenty
}

/// Formats a percentage quantized to 0.1 points, dropping a trailing `.0`.
pub fn format_percent(value: f64) -> String {
    let rounded = ((value * 10.0).round() / 10.0).clamp(0.0, 100.0);
    if rounded.fract() == 0.0 { format!("{rounded:.0}") } else { format!("{rounded:.1}") }
}

/// Single ASCII progress bar for a pooled percentage allowance, e.g. `[################----]`.
pub fn google_usage_bar(used_percent: f64, width: usize) -> String {
    let filled = if used_percent <= 0.0 {
        0
    } else {
        ((used_percent.clamp(0.0, 100.0) / 100.0) * width as f64).round().clamp(1.0, width as f64) as usize
    };
    format!("[{}{}]", "#".repeat(filled), "-".repeat(width - filled))
}

fn google_tone_color(cx: &DialogCx, used_percent: f64) -> Option<Color> {
    if used_percent >= 95.0 {
        Some(cx.theme.text.feedback.error.base)
    } else if used_percent >= 80.0 {
        Some(cx.theme.text.feedback.warning.base)
    } else {
        None
    }
}

/// `formatDollars`: whole amounts without cents, and a sliver as `<$0.01`.
pub fn format_dollars(value: f64) -> String {
    if value > 0.0 && value < 0.01 {
        return "<$0.01".into();
    }
    let negative = value < 0.0;
    let text = if value.fract() == 0.0 { format!("{:.0}", value.abs()) } else { format!("{:.2}", value.abs()) };
    let (whole, cents) = text.split_once('.').map_or((text.as_str(), None), |(w, c)| (w, Some(c)));
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if negative { "-" } else { "" };
    match cents {
        Some(cents) => format!("{sign}${grouped}.{cents}"),
        None => format!("{sign}${grouped}"),
    }
}

/// `formatReset`: the time today, else the day with the time unless it is midnight here.
pub fn format_reset(at: f64) -> String {
    format_reset_at(at, time::now_ms())
}

fn format_reset_at(at: f64, now: i64) -> String {
    let Some(date) = Zone::Local.at(at as i64) else { return "Invalid Date".into() };
    let time = date.short_time();
    if Zone::Local.at(now).is_some_and(|now| now.date == date.date) {
        return format!("{time} today");
    }
    let day = date.month_day();
    if date.hour == 0 && date.minute == 0 {
        return day;
    }
    format!("{day}, {time}")
}

/// `limitScope`: who spends from a limit, and which models it pools.
pub fn limit_scope(budget: &UsageLimitsBudget, workspace: Option<&str>) -> String {
    let who = if matches!(budget.scope, UsageLimitsBudgetScope::Each) {
        "Only you".to_owned()
    } else if budget.shared {
        format!("Everyone in {}", workspace.unwrap_or("the workspace"))
    } else {
        "You and others".to_owned()
    };
    if matches!(budget.per, UsageLimitsBudgetPer::Model) {
        return who;
    }
    format!("{who} · {}", limit_models(budget))
}

fn limit_models(budget: &UsageLimitsBudget) -> String {
    if matches!(budget.coverage, UsageLimitsBudgetCoverage::All) {
        return "All models".into();
    }
    let vendors = (!budget.vendors.is_empty()).then(|| list(&budget.vendors));
    let price = budget.input_price_at_least.map(|price| format!("{} per 1M", format_dollars(price)));
    match (vendors, price) {
        (Some(vendors), Some(price)) => format!("{vendors} models over {price}"),
        (Some(vendors), None) => format!("All {vendors} models"),
        (None, Some(price)) => format!("Models over {price}"),
        (None, None) => {
            let names: Vec<&str> = budget.models.iter().map(|model| model.name.as_str()).collect();
            if names.len() > 3 {
                return format!("{} +{} more", names[..3].join(", "), names.len() - 3);
            }
            names.join(", ")
        }
    }
}

fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

impl Local {
    pub fn model_usage(&self, model: &ModelInfo) -> Option<ModelUsage> {
        let info = self.usage()??;
        model_usage(&info, model, self.provider(&model.provider_id.0).as_ref())
    }
}

pub fn show(local: &Rc<Local>) {
    local.load_usage(true);
    local.dialogs.replace(
        bind!(local, |local, cx| {
            build(cx, &local)
        }, else View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

pub fn show_google(local: &Rc<Local>) {
    local.dialogs.replace(
        bind!(local, |local, cx| {
            build_google(cx, &local, false)
        }, else View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

#[derive(Clone)]
struct Row {
    model: ModelInfo,
    usage: ModelUsage,
    level: Level,
}

fn key(model: &ModelInfo) -> String {
    format!("{}/{}", model.provider_id.0, model.id)
}

fn rows(local: &Local) -> Vec<Row> {
    // The limits and providers are read once for the catalog, not copied for each model.
    let Some(Some(info)) = local.usage() else { return Vec::new() };
    let mut rows: Vec<Row> = local.providers(|providers| {
        local.models(|models| {
            models
                .iter()
                .filter_map(|model| {
                    let provider = providers.iter().find(|provider| provider.id.0 == model.provider_id.0);
                    let usage = model_usage(&info, model, provider)?;
                    let level = level(&usage, model);
                    Some(Row { model: model.clone(), usage, level })
                })
                .collect()
        })
    });
    rows.sort_by(|a, b| locale_compare(&a.model.name, &b.model.name));
    rows
}

fn build_google(cx: &Rc<DialogCx>, local: &Rc<Local>, standalone: bool) -> View {
    let app = &cx.app;
    let theme = &cx.theme;
    let head = if standalone {
        header(cx, HeaderProps::new("Usage"))
    } else {
        let title = Text::new(app, vec!["Usage › ".fg(theme.text.muted), "Google AI Ultra".fg(theme.text.base)])
            .fg(theme.text.base);
        header(cx, HeaderProps { title_view: Some(title.as_any()), ..HeaderProps::default() })
    };
    let google = local.usage().flatten().and_then(|info| info.google);
    let body = match google {
        Some(UsageLimitsGoogle::Available(value)) => {
            let fg = google_tone_color(cx, value.used_percent).unwrap_or(theme.text.base);
            let used = format_percent(value.used_percent);
            let remaining = format_percent(value.remaining_percent);
            let summary = View::new(app);
            if standalone {
                summary.add(&Text::new(app, "Google AI Ultra").fg(theme.text.base).bold());
            }
            summary.add(&Text::new(app, format!("Monthly allowance: {used}% used ({remaining}% remaining)")).fg(fg));
            summary.add(&Text::new(app, format!("{} {used}% used", google_usage_bar(value.used_percent, 20))).fg(fg));
            if let Some(resets_at) = value.resets_at {
                summary.add(&Text::new(app, format!("Resets {}", format_reset(resets_at))).fg(theme.text.muted));
            }
            let view = View::new(app).gap(1).child(&summary);
            if value.used_percent > 0.0 && !value.models.is_empty() {
                let breakdown = View::new(app)
                    .child(&Text::new(app, "Usage by model (share of total usage):").fg(theme.text.muted));
                for item in &value.models {
                    breakdown.add(
                        &Text::new(app, format!("  {}: {}%", item.name, format_percent(item.percent)))
                            .fg(theme.text.base),
                    );
                }
                view.add(&breakdown);
            }
            view
        }
        _ => {
            let view = View::new(app);
            if standalone {
                view.add(&Text::new(app, "Google AI Ultra").fg(theme.text.base).bold());
            }
            view.add(&Text::new(app, "Usage temporarily unavailable").fg(theme.text.muted).wrap(WrapMode::Word));
            view
        }
    };
    layout(cx, &head, &body, None)
}

fn build(cx: &Rc<DialogCx>, local: &Rc<Local>) -> View {
    let error = cx.theme.text.feedback.error.base;
    let warning = cx.theme.text.feedback.warning.base;
    let state = local.usage();
    // Reopen on a state change because signed-out, loading, Google-only and ready states use different layouts, and
    // the header reads differently with a Go or Google allowance.
    let layout_key = |local: &Local| {
        local.usage().map(|info| info.map(|info| (info.workspace.is_some(), info.go.is_some(), info.google.is_some())))
    };
    let shown = layout_key(local);
    let weak = Rc::downgrade(local);
    let reopened = Rc::new(Cell::new(false));
    let handle: Rc<RefCell<Option<Select<String>>>> = Rc::default();
    let refresh = handle.clone();
    let active: Rc<RefCell<Option<String>>> = Rc::default();
    let selected = active.clone();
    // The rows change with the catalog and the limits, not with the selection, so a move only redraws their footers.
    let listed = Rc::new(RefCell::new(rows(local)));
    let relisted = listed.clone();
    cx.on_close(local.subscribe(bind!(weak, |local| {
        if reopened.get() {
            return;
        }
        if layout_key(&local) != shown {
            reopened.set(true);
            let again = local.clone();
            local.app.defer(move |_| show(&again));
            return;
        }
        *relisted.borrow_mut() = rows(&local);
        if let Some(handle) = refresh.borrow().as_ref() {
            handle.set_options(options(&local, &relisted.borrow(), &selected.borrow(), warning, error));
        }
    })));
    let Some(info) = state else { return message(cx, "Usage", "Loading…", false) };
    let Some(info) = info else {
        return message(
            cx,
            "Usage",
            "Sign in to OpenCode Console with /connect to see your workspace's usage limits.",
            true,
        );
    };
    if info.workspace.is_none() && info.google.is_some() {
        return build_google(cx, local, true);
    }
    let resets = listed.borrow().iter().map(|row| row.usage.resets_at).fold(f64::INFINITY, f64::min);
    let description = [
        info.workspace.as_ref().and_then(|workspace| workspace.name.as_ref()).map(|name| format!("Workspace: {name}")),
        (!listed.borrow().is_empty()).then(|| {
            let label = if info.go.is_some() || info.google.is_some() { "Console limits reset" } else { "Resets" };
            format!("{label} {}", format_reset(resets))
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let mut props = SelectProps::new("Usage", options(local, &listed.borrow(), &None, warning, error));
    props.description = Some(description);
    props.placeholder = Some("Search models".into());
    let (app, muted) = (cx.app.clone(), cx.theme.text.muted);
    props.empty_view = Some(Rc::new(move || {
        View::new(&app)
            .padding_x(DIALOG_LIST_INSET)
            .child(
                &Text::new(
                    &app,
                    "No limits apply to your models. Paid models stop only if the workspace runs out of credits.",
                )
                .fg(muted)
                .wrap(WrapMode::Word),
            )
            .as_any()
    }));
    let weak = Rc::downgrade(local);
    let chosen = listed.clone();
    props.on_select = Some(Rc::new(bind!(weak, |local, option: &SelectOption<String>| {
        if option.value.starts_with("google:") {
            show_google(&local);
            return;
        }
        let row = chosen.borrow().iter().find(|row| key(&row.model) == option.value).cloned();
        if let Some(row) = row {
            crate::dialogs::usage_model::show(&local, row.model);
        }
    })));
    let weak = Rc::downgrade(local);
    let refresh = handle.clone();
    props.on_move = Some(Rc::new(move |option: &SelectOption<String>| {
        if active.borrow().as_ref() == Some(&option.value) {
            return;
        }
        *active.borrow_mut() = Some(option.value.clone());
        let (Some(local), Some(handle)) = (weak.upgrade(), refresh.borrow().clone()) else { return };
        let active = active.clone();
        let app = local.app.clone();
        // The footer follows the selection; set the rows after the move finishes.
        let listed = listed.clone();
        app.defer(move |_| handle.set_options(options(&local, &listed.borrow(), &active.borrow(), warning, error)));
    }));
    let (view, select) = select::select(cx, props);
    *handle.borrow_mut() = Some(select);
    // `on_move` holds `handle`; closing takes the select out, which ends the cycle.
    cx.on_close(opentui::keymap::Disposer::new(move || drop(handle.take())));
    view
}

/// Google AI Ultra and OpenCode Go allowances, then what the Console limits leave each model.
fn options(
    local: &Local,
    rows: &[Row],
    active: &Option<String>,
    warning: Color,
    error: Color,
) -> Vec<SelectOption<String>> {
    let info = local.usage().flatten();
    let google = info.as_ref().and_then(|info| info.google.clone());
    let go = info.and_then(|info| info.go);
    let category = (go.is_some() || google.is_some()).then(|| "Console limits".to_owned());
    let mut options = Vec::new();
    if let Some(google) = google {
        match google {
            UsageLimitsGoogle::Available(value) => {
                let bar = google_usage_bar(value.used_percent, 20);
                let remaining = format!("{}% remaining", format_percent(value.remaining_percent));
                let reset = value.resets_at.map_or_else(String::new, |at| format!(" · resets {}", format_reset(at)));
                let mut option = SelectOption::new("Monthly allowance", "google:allowance".to_owned())
                    .category("Google AI Ultra")
                    .description(format!("{bar} {remaining}{reset}"))
                    .footer(format!("{}% used", format_percent(value.used_percent)));
                if value.used_percent >= 95.0 {
                    option.footer_color = Some(error);
                } else if value.used_percent >= 80.0 {
                    option.footer_color = Some(warning);
                }
                options.push(option);
                if value.used_percent > 0.0 {
                    for item in value.models {
                        options.push(
                            SelectOption::new(format!("  {}", item.name), format!("google:model:{}", item.model_id))
                                .category("Google AI Ultra")
                                .description("share of total usage")
                                .footer(format!("{}%", format_percent(item.percent))),
                        );
                    }
                }
            }
            _ => {
                options.push(
                    SelectOption::new("Monthly allowance", "google:allowance".to_owned())
                        .category("Google AI Ultra")
                        .description("Usage temporarily unavailable"),
                );
            }
        }
    }
    if let Some(go) = go {
        for (title, meter) in [("5-hour", go.rolling), ("Weekly", go.weekly), ("Monthly", go.monthly)] {
            let mut option = SelectOption::new(title, format!("go:{title}"))
                .category("OpenCode Go")
                .description(format!("resets {}", format_reset(meter.resets_at)))
                .footer(format!("{}% used", (meter.percent + 0.5).floor()));
            option.footer_color = meter.limited.then_some(error);
            options.push(option);
        }
    }
    // Spend shared between models would look counted twice on every row, so only the selected one shows it.
    let first = options.first().map(|option| option.value.clone()).or_else(|| rows.first().map(|row| key(&row.model)));
    let selected = active.clone().or(first);
    options.extend(rows.iter().map(|row| {
        let value = key(&row.model);
        let mut option = SelectOption::new(row.model.name.clone(), value.clone());
        option.category = category.clone();
        if selected.as_ref() == Some(&value) {
            option.footer = Some(format!("{} left", format_dollars(row.usage.left)));
        }
        if matches!(row.level, Level::Out | Level::Reached) {
            option.footer_color = Some(error);
        }
        option
    }));
    options
}

pub(crate) fn message(cx: &DialogCx, title: &str, text: &str, wrap: bool) -> View {
    let head = header(cx, HeaderProps::new(title));
    let body = Text::new(&cx.app, text).fg(cx.theme.text.muted);
    if wrap {
        body.wrap(WrapMode::Word);
    }
    layout(cx, &head, &body, None)
}
