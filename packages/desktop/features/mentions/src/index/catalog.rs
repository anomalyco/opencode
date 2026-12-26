//! The two informational groups follow all actionable results, including plugin rows.
use opencode_kit::mention::CatalogRef;
use opencode_search::case_fold::lower_query;

use super::{Item, Kind, MentionsHost, Target, fuzzysort};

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
    let models = host.mention_models().iter().filter(|m| !m.hidden()).map(|m| {
        let name = if m.name.is_empty() { m.id() } else { &m.name };
        let target = CatalogRef::Model { name: name.into(), provider: m.provider().into(), id: m.id().into() };
        (target, format!("{}/{}", m.provider(), m.id()), m.group.as_str())
    });
    append_group(items, &needle, Kind::Model, models);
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
