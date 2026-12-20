//! Model picker sections and provider ordering.

use crate::order::{collapse_aliases, dedup_aliases, newest_first, same_name};
use crate::{FAVORITES, FREE, Item, Model, Pickers, RECENT, search, workspace};

fn score_model<'a>(query: &str, m: &'a Model) -> Option<(i64, &'a Model)> {
    let fields = [m.name.as_ref(), m.group.as_ref(), m.provider(), m.id()];
    search::score(query, &fields).map(|score| (score, m))
}

fn eq_no_spaces(text: &str, tight: &str) -> bool {
    text.bytes().filter(|&b| b != b' ').eq(tight.bytes())
}

fn contains_no_spaces(text: &str, tight: &str) -> bool {
    if !text.as_bytes().contains(&b' ') {
        return text.contains(tight);
    }
    let mut bytes = tight.bytes();
    let Some(first) = bytes.next() else {
        return true;
    };
    let tb = text.as_bytes();
    tb.iter().enumerate().any(|(i, &b)| {
        b == first
            && tb[i + 1..]
                .iter()
                .copied()
                .filter(|&c| c != b' ')
                .take(bytes.len())
                .eq(bytes.clone())
    })
}

/// Mirrors `opencode_search::model_search::score`'s `named` threshold (exact/prefix/contains on
/// normalized or space-stripped fields) using pre-normalized `needle` / `tight`, so hidden models
/// that cannot pass `search::named` avoid re-normalizing the query or running `scattered`.
fn has_named_field(needle: &str, tight: &str, fields: &[&str]) -> bool {
    !needle.is_empty()
        && fields.iter().any(|field| {
            let text = search::normalize(field);
            text.contains(needle) || contains_no_spaces(&text, tight)
        })
}

fn is_exact_name_or_id(needle: &str, tight: &str, m: &Model) -> bool {
    if needle.is_empty() {
        return false;
    }
    [m.name.as_ref(), m.id()].into_iter().any(|field| {
        let text = search::normalize(field);
        text == needle || eq_no_spaces(&text, tight)
    })
}

/// Groups `models` by provider id in the order each provider first appears.
fn group_by_provider<'a>(models: impl IntoIterator<Item = &'a Model>) -> Vec<(String, Vec<&'a Model>)> {
    let mut out: Vec<(String, Vec<&'a Model>)> = Vec::new();
    for m in models {
        match out.iter_mut().find(|(p, _)| p.as_str() == m.provider()) {
            Some((_, list)) => list.push(m),
            None => out.push((m.provider().to_owned(), vec![m])),
        }
    }
    out
}

/// The model list, as Desktop's (`packages/app/src/providers/models/picker-sections.ts`
/// `pickerSections`, `select-dialog.tsx`): with no search, Favorites then Recent lead it, each
/// only when it has a model (with their provider after the name), and their models leave their
/// provider's group, so none is listed twice. Recent is left out while `show_recent` is off
/// (Settings › General › Show recent models). Console workspace providers list together at the
/// first managed provider's position (even when a search hides the workspace root). Free models
/// leave their provider for a group of their own, always last (both when browsing and searching).
///
/// A search lists what it finds best first (an exact field match, then prefix, substring, or
/// letters in order, with the newest model breaking ties), each provider's models together:
/// [`search::score`] finds a typo as well as a word (t1389), and one model under two ids is
/// listed once.
///
/// With no search, each provider's shown models go newest first and the providers in Desktop's
/// order (`select-dialog.tsx:85-98`, `:496`): its popular ones first, then the rest by name.
pub(super) fn model_items(pk: &Pickers, current: &str, show_recent: bool) -> Vec<Item> {
    // Rows are grouped by the provider's id; the header says its name as sent.
    let item = |m: &Model, group: &str, heading: &str, note: bool| Item {
        key: m.key.to_string(), label: m.name.to_string(), group: group.to_owned(), heading: heading.to_owned(),
        note: if note { m.group.to_string() } else { String::new() }, free: m.free(), latest: m.latest(),
        workspace: None,
    };
    let current = &pk.standard_key(current);
    let provider_filter = pk.provider_filter.as_deref();
    let matches_provider = |m: &Model| provider_filter.is_none_or(|p| m.provider() == p);
    let searching = !pk.search.text.trim().is_empty();
    let (favorites, recent, raw_groups) = if searching {
        let visible_hits: Vec<(i64, &Model)> = pk.catalog.models.iter()
            .filter(|m| !m.is_speed() && pk.visible(m) && matches_provider(m))
            .filter_map(|m| score_model(&pk.search.text, m))
            .collect();
        let has_named_visible = visible_hits.iter().any(|(score, _)| search::named(*score));
        let needle = search::normalize(&pk.search.text);
        let tight = needle.replace(' ', "");
        let hidden_hits: Vec<(i64, &Model)> = if needle.is_empty() {
            Vec::new()
        } else {
            pk.catalog.models.iter()
                .filter(|m| pk.discoverable_in_search(m) && matches_provider(m))
                .filter(|m| {
                    has_named_field(&needle, &tight, &[m.name.as_ref(), m.id()])
                        || (!has_named_visible && has_named_field(&needle, &tight, &[m.group.as_ref(), m.provider()]))
                })
                .filter_map(|m| score_model(&pk.search.text, m))
                .filter(|(score, _)| search::named(*score))
                .collect()
        };
        let hits: Vec<(i64, &Model)> = if has_named_visible {
            visible_hits.into_iter().chain(hidden_hits).collect()
        } else if !hidden_hits.is_empty() {
            hidden_hits
        } else {
            visible_hits
        };
        let mut kept: Vec<(usize, u8, i64, &Model)> = collapse_aliases(hits, current, &pk.prefs)
            .into_iter()
            .enumerate()
            .map(|(seq, (score, m))| {
                let tier = if pk.visible(m) {
                    if search::named(score) { 2 } else { 0 }
                } else if is_exact_name_or_id(&needle, &tight, m) {
                    2
                } else {
                    1
                };
                (seq, tier, score, m)
            })
            .collect();
        kept.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| newest_first(a.3, b.3)).then_with(|| a.0.cmp(&b.0)));
        (Vec::new(), Vec::new(), group_by_provider(kept.into_iter().map(|(_, _, _, m)| m)))
    } else {
        let prefs = &pk.prefs;
        let find = |k: &str| {
            let std_key = pk.standard_key(k);
            pk.catalog.models.find_key(&std_key).filter(|m| !m.is_speed() && pk.visible(m) && matches_provider(m))
        };
        let cur = find(current);
        let favorites = dedup_aliases(prefs.favorites.iter().filter_map(|k| find(k)), current, prefs);
        // With Show recent models off, Recent lists nothing and so takes no model out of its
        // provider's group.
        let recent = if show_recent {
            dedup_aliases(
                prefs.recent.iter()
                    .filter_map(|k| find(k))
                    .filter(|m| !favorites.iter().any(|f| same_name(m, f)))
                    .map(|m| cur.filter(|c| same_name(m, c)).unwrap_or(m)),
                current,
                prefs,
            )
        } else {
            Vec::new()
        };
        let mut rest: Vec<(usize, &Model)> = dedup_aliases(
            pk.catalog.models.iter()
                .filter(|m| !m.is_speed() && pk.visible(m) && matches_provider(m) && !favorites.iter().chain(&recent).any(|x| same_name(m, x))),
            current,
            prefs,
        )
        .into_iter()
        .enumerate()
        .collect();
        rest.sort_unstable_by(|&(ia, a), &(ib, b)| cmp_provider_rank(a, b).then_with(|| newest_first(a, b)).then_with(|| ia.cmp(&ib)));
        (favorites, recent, group_by_provider(rest.into_iter().map(|(_, m)| m)))
    };

    let split = opencode_kit::model::split_free_models(raw_groups);
    let managed = pk.console_provider_ids();
    let first_managed = split.groups.iter().position(|g| managed.contains(&g.category));

    let mut out: Vec<Item> = favorites.iter().map(|m| item(m, FAVORITES, opencode_i18n::t!("dialog.model.favorites"), true))
        .chain(recent.iter().map(|m| item(m, RECENT, opencode_i18n::t!("dialog.model.recent"), true)))
        .collect();
    let mut push_group = |g: &opencode_kit::model::ModelGroup<'_>| {
        out.extend(g.items.iter().map(|m| item(m, m.provider(), &m.group, false)));
    };
    for (idx, group) in split.groups.iter().enumerate() {
        if !managed.contains(&group.category) { push_group(group); }
        else if Some(idx) == first_managed { split.groups.iter().filter(|g| managed.contains(&g.category)).for_each(&mut push_group); }
    }
    if let Some(free) = split.free {
        let heading = opencode_i18n::t!("dialog.model.group.free");
        out.extend(free.items.into_iter().map(|m| item(m, FREE, heading, false)));
    }
    workspace::apply_workspace_grouping(pk, out)
}

/// Desktop's `popularProviders` (`providers/catalog/order.ts`), which lead the list in this order.
// `packages/app/src/providers/catalog/order.ts` (`opencode#66736`).
const POPULAR: [&str; 10] = ["opencode-go", "opencode", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google", "openrouter", "vercel"];

fn cmp_fold(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.as_bytes().iter().map(u8::to_ascii_lowercase).cmp(b.as_bytes().iter().map(u8::to_ascii_lowercase));
    }
    if a.contains('Σ') || b.contains('Σ') {
        return a.to_lowercase().cmp(&b.to_lowercase());
    }
    a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase))
}

pub(crate) fn cmp_provider_rank(a: &Model, b: &Model) -> std::cmp::Ordering {
    let pa = POPULAR.iter().position(|p| *p == a.provider()).unwrap_or(POPULAR.len());
    let pb = POPULAR.iter().position(|p| *p == b.provider()).unwrap_or(POPULAR.len());
    pa.cmp(&pb).then_with(|| if pa == POPULAR.len() { cmp_fold(&a.group, &b.group) } else { std::cmp::Ordering::Equal })
}
