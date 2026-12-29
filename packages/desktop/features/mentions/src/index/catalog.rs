//! Project and model references, and the models offered for subagent tags.
use opencode_kit::mention::CatalogRef;
use opencode_search::case_fold::lower_query;

use super::{Item, Kind, MentionsHost, Target, fuzzysort};

/// Which catalog rows the popover lists and which model catalog and visibility settings it used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogStamp {
    /// Subagent models in place of files, instead of the project and model references.
    pub subagents: bool,
    pub id: u64,
    pub version: u64,
    pub visibility: Option<(u64, u64)>,
}

pub(super) fn append(host: &dyn MentionsHost, query: &str, items: &mut Vec<Item>) {
    let needle = lower_query(query);
    let projects = host.mention_projects().iter().filter(|p| {
        !p.directory.is_empty() && !p.id.is_empty() && p.id != "global"
    }).map(|p| {
        let name = if p.name.is_empty() { opencode_kit::path::basename(&p.directory) } else { &p.name };
        let target = CatalogRef::Project { name: name.into(), directory: p.directory.clone(), id: p.id.clone() };
        (target, p.directory.clone(), p.id.as_str())
    });
    append_group(items, &needle, Kind::Project, projects);
    let models = host.mention_models(false).filter(|m| !m.hidden()).map(|m| {
        let name = if m.name.is_empty() { m.id() } else { &m.name };
        let target = CatalogRef::Model { name: name.into(), provider: m.provider().into(), id: m.id().into() };
        (target, format!("{}/{}", m.provider(), m.id()), m.group.as_str())
    });
    append_group(items, &needle, Kind::Model, models);
}

/// Models enabled in Settings, with their reasoning levels when searching.
pub(super) fn append_subagents(host: &dyn MentionsHost, query: &str, items: &mut Vec<Item>) {
    let needle = lower_query(query);
    let models = host.mention_models(true).flat_map(|m| {
        let variants = if needle.is_empty() { &[] } else { m.variants.as_slice() };
        std::iter::once(None).chain(variants.iter().map(Some)).map(move |variant| {
            let name = if m.name.is_empty() { m.id() } else { &m.name };
            let detail = match variant {
                Some(variant) => format!("{}/{}#{variant}", m.provider(), m.id()),
                None => format!("{}/{}", m.provider(), m.id()),
            };
            let target = CatalogRef::Subagent {
                name: tag_name(name, variant.map_or("", String::as_str)),
                provider: m.provider().into(),
                id: m.id().into(),
                variant: variant.cloned(),
            };
            (target, detail, m.group.as_str())
        })
    });
    append_group(items, &needle, Kind::SubagentModel, models);
}

/// "Fable 5.1" at `xhigh` becomes `fable5.1-xhigh`, as the TUI names it (`packages/tui/src/prompt/model-tag.ts`).
fn tag_name(name: &str, variant: &str) -> String {
    let mut out = String::with_capacity(name.len() + variant.len() + 1);
    // What separates the next character from the last: whether it is only blanks.
    let mut gap: Option<bool> = None;
    for c in name.chars().chain([' ']).chain(variant.chars()).flat_map(char::to_lowercase) {
        if !c.is_alphanumeric() && !matches!(c, '.' | '_' | '-') {
            gap = Some(gap.unwrap_or(true) && c.is_whitespace());
            continue;
        }
        if let Some(blank) = gap.take()
            && !(blank && c.is_ascii_digit() && out.ends_with(char::is_alphabetic))
        {
            out.push('-');
        }
        out.push(c);
    }
    out.trim_matches('-').to_owned()
}

fn append_group<'a>(
    out: &mut Vec<Item>,
    query: &str,
    kind: Kind,
    rows: impl Iterator<Item = (CatalogRef, String, &'a str)>,
) {
    let multi = query.chars().any(char::is_whitespace);
    let mut rows: Vec<_> = rows.filter(|(target, detail, _)| {
        !multi || target.name().to_lowercase().contains(query) || detail.to_lowercase().contains(query)
    }).collect();
    let order = if query.is_empty() || multi {
        (0..rows.len()).collect()
    } else {
        let targets: Vec<_> = rows.iter().map(|(target, detail, alias)| {
            [Target::new(target.name()), Target::new(detail), Target::new(alias)]
        }).collect();
        let objects: Vec<_> = targets.iter().map(|t| &t[..]).collect();
        fuzzysort::go(query, &objects)
    };
    for idx in order {
        let (target, description, _) = &mut rows[idx];
        out.push(Item {
            key: target.key(), kind, label: target.name().into(), description: std::mem::take(description),
            content: format!("@{}", target.name()), recent: false,
        });
    }
}
