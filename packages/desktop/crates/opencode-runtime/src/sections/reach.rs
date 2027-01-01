//! How far a drag travels: the stretch of the list holding every place it can land.

use std::collections::HashMap;

use super::model::{self, BlockPos, Drop, INDEX_THRESHOLD, Item, Layout, SectionStyle};

/// `[top, bottom]` in content points, infinite toward an end of the list the drag can go to.
pub type Reach = [f32; 2];

/// The whole list.
pub const EVERYWHERE: Reach = [f32::NEG_INFINITY, f32::INFINITY];

/// How far tab `lead` travels. One in its project's group stays among that group's rows, or goes
/// up to a person's sections, which stand above the groups; any other goes everywhere.
pub(super) fn tab_reach(layout: &Layout, lead: &str) -> Reach {
    let mut sections_above = false;
    for block in &layout.blocks {
        let BlockPos::Section { id, rows, .. } = block else { continue };
        if !model::is_group(id) {
            sections_above = true;
        } else if let (Some(first), Some(last)) = (rows.first(), rows.last())
            && rows.iter().any(|r| r.uid == lead)
        {
            return [if sections_above { f32::NEG_INFINITY } else { first.pill[0] }, last.pill[1]];
        }
    }
    EVERYWHERE
}

/// The slots section `id` (at `from`) moves among: project groups stay below a person's sections,
/// so a section moves among the sections and a group among the groups.
pub(super) fn section_slots(items: &[Item], id: &str, from: usize) -> [usize; 2] {
    let grouped = |it: &Item| matches!(it, Item::Section(s) if model::is_group(&s.id));
    if model::is_group(id) {
        return [items.iter().position(grouped).unwrap_or(from), items.len() - 1];
    }
    [0, items.iter().rposition(|it| !grouped(it)).unwrap_or(0)]
}

/// How far a section moving among `slots` travels.
pub(super) fn section_reach(layout: &Layout, [lo, hi]: [usize; 2], style: SectionStyle) -> Reach {
    let span = |i: usize| layout.blocks.get(i).map(|b| b.visual_span(style));
    [
        if lo == 0 { None } else { span(lo) }.map_or(f32::NEG_INFINITY, |s| s[0]),
        if hi + 1 >= layout.blocks.len() { None } else { span(hi) }.map_or(f32::INFINITY, |s| s[1]),
    ]
}

/// Under Group by Project a tab's group comes from its project: it lands in a section, in its own
/// project's group, or out of a section among the groups (which puts it in its own); never in
/// another project's group, nor out of its group into none.
pub(super) fn fits_group(items: &[Item], uids: &[String], drop: &Drop, g: &model::Grouping) -> bool {
    if g.groups.is_empty() {
        return true;
    }
    let holder = |u: &str| items.iter().find_map(|it| match it {
        Item::Section(s) if s.members.iter().any(|m| m == u) => Some(s.id.as_str()),
        _ => None,
    });
    let target = match drop {
        Drop::Into { id, .. } => Some(id.as_str()),
        Drop::Before(u) | Drop::After(u) => holder(u),
        Drop::BeforeSection(_) | Drop::End => None,
    };
    match target {
        Some(id) if model::is_group(id) => uids.iter().all(|u| g.group_of(u) == id),
        Some(_) => true,
        None => {
            let members = model::section_members(items);
            if uids.len() > INDEX_THRESHOLD && members > INDEX_THRESHOLD {
                let mut in_group: HashMap<&str, bool> = HashMap::with_capacity(members);
                for it in items {
                    if let Item::Section(s) = it {
                        let grouped = model::is_group(&s.id);
                        for m in &s.members { in_group.entry(m.as_str()).or_insert(grouped); }
                    }
                }
                uids.iter().all(|u| !in_group.get(u.as_str()).copied().unwrap_or(false))
            } else {
                uids.iter().all(|u| !holder(u).is_some_and(model::is_group))
            }
        }
    }
}
