use opencode_i18n::t;
use opencode_kit::client::LocalModelEntry;
use opencode_ui::dialog::{self as dlg, DialogSize};
use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::UI;
use opencode_ui::widgets::{self, Fit};
use rune::{Cx, El, Key, KeyEvent, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use super::{Event, List, Open, Page, Phase, Pull, REGISTRIES, Typing};
use crate::App;

pub(super) fn layer(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(open) = s.local_models_open() else { return Vec::new() };
    let win = widgets::dialog_window(cx, *s.zoom);
    let size = DialogSize::Large;
    let body = match &open.page {
        Page::Results { list, typing, .. } => results(p, open, list, matches!(typing, Typing::Waiting { .. })),
        Page::Variants { provider, repo, list } => variants(p, provider, repo, list),
        Page::Pull(pull) => pulling(p, pull),
    };
    let card = dlg::compact_list_surface(p, "local-models-dialog", t!("rune.localModels.title"))
        .child(body)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| {
            s.close_local_models();
            tx.animated();
        });
    widgets::sized_modal("local-models", p, size, Fit::Fixed, win, card)
}

fn size_label(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        return format!("{:.1} GB", bytes as f64 / 1e9);
    }
    if bytes >= 1_000_000 {
        return format!("{} MB", (bytes as f64 / 1e6).round());
    }
    format!("{} KB", (bytes as f64 / 1e3).round())
}

/// The download size and how much of the runtime machine's model memory it takes, coloured by
/// llmman's own thresholds.
fn fit_label(p: &Pal, entry: &LocalModelEntry) -> El {
    let (words, color) = match (entry.size, entry.fit) {
        (None, _) => (t!("rune.localModels.sizeUnknown").to_string(), p.faint),
        (Some(size), None) => (size_label(size), p.muted),
        (Some(size), Some(fit)) => {
            let mut words = format!("{} · {fit}%", size_label(size));
            if fit > 100 {
                words.push(' ');
                words.push_str(t!("rune.localModels.willNotFit"));
            }
            (words, if fit > 90 { p.danger } else if fit > 60 { p.warning } else { p.success })
        }
    };
    text(words).font(UI).color(color)
}

fn item(p: &Pal, key: String, title: String, trailing: El, pick: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(title.clone())
        .focusable(true)
        .focus_default(p)
        .w_full()
        .h(28.0)
        .px(6.0)
        .gap(16.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .child(row().grow(1.0).shrink().min_w(0.0).child(text(title).font(UI).color(p.text).shrink().truncate()))
        .child(trailing)
        .on_press(pick)
}

fn note(p: &Pal, words: impl Into<String>) -> El {
    row().w_full().px(6.0).py(4.0).child(text(words.into()).font(UI).color(p.muted).w_full().wrap())
}

fn list_body(p: &Pal, rows: Vec<El>) -> El {
    scroller("local-models-scroll")
        .bar(Bar::MenuScroll)
        .build::<App>(p, col().w_full().grow(1.0).shrink().min_h(0.0), col().w_full().px(6.0).pb(6.0).gap(2.0).children(rows))
}

fn results(p: &Pal, open: &Open, list: &List, typing: bool) -> El {
    let placeholder = if open.searcher().is_some() {
        t!("rune.localModels.search.placeholder")
    } else {
        t!("rune.localModels.name.placeholder")
    };
    let field = dlg::compact_search_field_colored(&open.search, p, "local-models-search", placeholder, p.faint)
        .label_static(placeholder)
        .on_edit_opt(|s: &mut App| s.local_models_search_mut())
        .on_input_change(|s: &mut App, tx: &mut Tx| {
            let Some(text) = s.local_models_open().map(|o| o.search.text.clone()) else { return };
            s.local_models_event(Event::Typed(text), tx);
        })
        .on_input_key(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| submit(s, ev, tx));
    let search = col()
        .w_full()
        .pt(6.0)
        .px(6.0)
        .pb(2.0)
        .gap(6.0)
        .child(dlg::compact_search_row("local-models-field", dlg::COMPACT_SEARCH_ROW, dlg::compact_search_icon(p), field, None).w_full())
        .child(rune::hairline(p.border).mx(-6.0));

    let name = open.search.text.trim().to_owned();
    let searching = typing || matches!(list, List::Loading(_));
    let found: Vec<El> = match list {
        List::Ready(items) if !searching => items
            .iter()
            .map(|entry| {
                let repo = entry.name.clone();
                let title = REGISTRIES.iter().find_map(|r| entry.name.strip_prefix(r)).unwrap_or(&entry.name).to_owned();
                item(p, format!("local-models-repo-{}", entry.name), title, fit_label(p, entry), move |s, tx| {
                    s.local_models_event(Event::Repo(repo.clone()), tx);
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    // Not offered mid-search, so that a half-typed search is not pulled.
    let exact: Vec<El> = if name.is_empty() || name.contains(char::is_whitespace) || searching {
        Vec::new()
    } else {
        open.runtimes
            .iter()
            .map(|runtime| {
                let (provider, model) = (runtime.provider_id.clone(), name.clone());
                let title = t!("rune.localModels.pullName", model = name).to_string();
                let trailing = text(runtime.name.clone()).font(UI).color(p.muted);
                item(p, format!("local-models-exact-{}", runtime.provider_id), title, trailing, move |s, tx| {
                    s.local_models_event(Event::Pull { provider: provider.clone(), model: model.clone() }, tx);
                })
            })
            .collect()
    };
    let mut rows = Vec::with_capacity(found.len() + exact.len() + 1);
    if searching {
        rows.push(note(p, t!("rune.localModels.searching")));
    }
    if let List::Failed(message) = list {
        rows.push(note(p, message.clone()));
    }
    let empty = found.is_empty() && exact.is_empty() && !searching && open.searcher().is_some();
    if is_reference(&name) {
        rows.extend(exact);
        rows.extend(found);
    } else {
        rows.extend(found);
        rows.extend(exact);
    }
    if empty && matches!(list, List::Ready(_)) {
        rows.push(note(p, t!("rune.localModels.empty")));
    }
    let hint = open.searcher().map_or_else(
        || t!("rune.localModels.name.hint").to_string(),
        |runtime| t!("rune.localModels.fitHint", runtime = runtime.name).to_string(),
    );
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .shrink()
        .child(search)
        .child(list_body(p, rows))
        .child(col().w_full().px(6.0).pb(4.0).child(note(p, hint)))
}

/// A tag or a registry makes `name` a reference to pull rather than words to search for.
fn is_reference(name: &str) -> bool {
    name.contains(':') || REGISTRIES.iter().any(|r| name.starts_with(r))
}

/// Enter pulls a reference, else opens the first result.
fn submit(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Enter {
        return false;
    }
    let Some(open) = s.local_models_open() else { return false };
    let Page::Results { list: List::Ready(items), typing: Typing::Settled, .. } = &open.page else { return false };
    let name = open.search.text.trim();
    let exact = open.runtimes.first().filter(|_| !name.is_empty() && (is_reference(name) || open.searcher().is_none()));
    let event = match (exact, items.first()) {
        (Some(runtime), _) => Event::Pull { provider: runtime.provider_id.clone(), model: name.to_owned() },
        (None, Some(first)) => Event::Repo(first.name.clone()),
        (None, None) => return false,
    };
    s.local_models_event(event, tx);
    true
}

fn heading(p: &Pal, title: String) -> El {
    row()
        .w_full()
        .pt(6.0)
        .px(6.0)
        .pb(6.0)
        .gap(8.0)
        .center_y()
        .child(dlg::dialog_back_button(p, "local-models-back").on_press(|s: &mut App, tx: &mut Tx| {
            if let Some(Page::Pull(pull)) = s.local_models_open().map(|o| &o.page)
                && matches!(pull.phase, Phase::Running { .. })
            {
                s.close_local_models();
                return;
            }
            s.local_models_back(tx);
        }))
        .child(text(title).font(dlg::TITLE).color(p.text).shrink().truncate())
}

fn variants(p: &Pal, provider: &str, repo: &str, list: &List) -> El {
    let rows = match list {
        List::Loading(_) => vec![note(p, t!("rune.localModels.variants.loading"))],
        List::Failed(message) => vec![note(p, message.clone())],
        List::Ready(items) if items.is_empty() => vec![note(p, t!("rune.localModels.variants.empty"))],
        List::Ready(items) => items
            .iter()
            .map(|entry| {
                let (provider, model) = (provider.to_owned(), entry.name.clone());
                let title = if entry.default {
                    format!("{} ({})", entry.tag, t!("rune.localModels.default"))
                } else {
                    entry.tag.clone()
                };
                item(p, format!("local-models-variant-{}", entry.name), title, fit_label(p, entry), move |s, tx| {
                    s.local_models_event(Event::Pull { provider: provider.clone(), model: model.clone() }, tx);
                })
            })
            .collect(),
    };
    col().w_full().h_full().min_h(0.0).shrink().child(heading(p, repo.to_owned())).child(list_body(p, rows))
}

fn pulling(p: &Pal, pull: &Pull) -> El {
    let runtime = pull.runtime.name.clone();
    let mut body = col().w_full().px(16.0).pb(16.0).gap(10.0).child(text(pull.model.clone()).font(UI).color(p.text).w_full().wrap());
    let action = match &pull.phase {
        Phase::Running { status, completed, total } => {
            let words = if status.is_empty() { t!("rune.localModels.starting").to_string() } else { status.clone() };
            body = body.child(text(words).font(UI).color(p.muted).w_full().wrap());
            if *total > 0 {
                let done = (*completed as f64 / *total as f64).min(1.0) as f32;
                let bar = row()
                    .key("local-models-bar")
                    .role("progressbar")
                    .label_static(t!("rune.localModels.title"))
                    .w_full()
                    .h(6.0)
                    .radius(3.0)
                    .fill(p.layer3)
                    .child(row().h(6.0).radius(3.0).fill(p.accent).grow(done))
                    .child(spacer().grow(1.0 - done));
                let count = format!("{}% · {} / {}", (done * 100.0).floor(), size_label(*completed), size_label(*total));
                body = body.child(bar).child(text(count).font(UI).color(p.muted));
            }
            let note = if pull.runtime.cancel_stops {
                t!("rune.localModels.stops").to_string()
            } else {
                t!("rune.localModels.continues", runtime = runtime).to_string()
            };
            body = body.child(text(note).font(UI).color(p.faint).w_full().wrap());
            if pull.runtime.cancel_stops { t!("common.cancel") } else { t!("rune.localModels.stopWatching") }
        }
        Phase::Failed(message) => {
            let words = if message.is_empty() { t!("rune.localModels.lost").to_string() } else { message.clone() };
            body = body.child(text(words).font(UI).color(p.danger).w_full().wrap());
            t!("common.close")
        }
        Phase::Done { listed } => {
            let words = if *listed { t!("rune.localModels.done") } else { t!("rune.localModels.doneUnlisted") };
            body = body.child(text(words).font(UI).color(p.success).w_full().wrap());
            t!("common.close")
        }
    };
    let button = widgets::button(action.to_string(), ButtonVariant::Neutral)
        .build(&opencode_ui::palette::kit(p))
        .key("local-models-action")
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.close_local_models();
            tx.animated();
        });
    body = body.child(row().w_full().child(spacer().grow(1.0)).child(button));
    col().w_full().child(heading(p, t!("rune.localModels.pulling", runtime = pull.runtime.name).to_string())).child(body)
}
