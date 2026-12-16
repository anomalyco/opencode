//! Build the mention popover and its suggestion rows.

use std::collections::HashMap;

use opencode_ui::palette::Pal;
use opencode_ui::style::SESSION as SPEECH_BUBBLE;
use rune::{Cx, El, icon};
use rune_theme_opencode::icons as ic;

use crate::list::{self, Row, Spec, popup};
use crate::{AttachedItem, Item, Kind, MentionsHost, attachment, index};

/// A row's mark (`editor.tsx:1916-1943`): 16 pt attachment preview/icon, `comment` (session) and
/// `post-skill` (skill), 14 pt `brain` (`size="small"`, `icon-info-active`), 16 pt file/folder.
fn row_icon(p: &Pal, item: &Item, attached: &HashMap<&str, &AttachedItem>) -> El {
    let ink = if p.dark { rune::Color::WHITE } else { rune::Color::BLACK };
    let info = rune::color::hex(if p.dark { "#fabbff" } else { "#912a9a" }).unwrap_or(p.info);
    match item.kind {
        Kind::Attachment => attachment::row_icon(p, item.key.strip_prefix("attachment:").and_then(|id| attached.get(id)).copied(), &item.label),
        Kind::Session => icon(&SPEECH_BUBBLE, 16.0).color(ink),
        Kind::Agent => icon(&ic::BRAIN, 14.0).color(info),
        Kind::Skill => icon(&ic::POST_SKILL, 16.0).color(ink),
        Kind::File => icon(rune_theme_opencode::file_icons::file(&item.label), 16.0).color(p.text),
        Kind::Reference => icon(rune_theme_opencode::file_icons::folder(item.key.strip_prefix("reference:").unwrap_or(&item.label), false), 16.0).color(p.text),
    }
}

fn prepare_view(host: &dyn MentionsHost, p: &Pal, width: f32, boundary: Option<f32>) -> Option<(Spec, Vec<Row>, Option<String>)> {
    host.mention_query()?;
    let items = index::mention_items_shared(host);
    let active = host.mention_active().map(str::to_owned);
    let att_count = items.iter().take_while(|i| i.kind == Kind::Attachment).count();
    let attachment_list = if att_count > 0 { host.mention_attachments() } else { Vec::new() };
    let attached_map: HashMap<&str, &AttachedItem> =
        attachment_list.iter().map(|a| (a.id.as_str(), a)).collect();
    let section = (att_count > 0 && att_count < items.len())
        .then(|| (opencode_i18n::t!("ui.promptInput.attachmentsSection").to_owned(), att_count));
    let rows = items
        .iter()
        .map(|i| Row {
            id: i.key.clone(),
            key: format!("mention-{}", i.key),
            label: i.label.clone(),
            lead: Some(row_icon(p, i, &attached_map)),
            description: i.description.clone(),
            trail: None,
        })
        .collect();
    let spec = Spec {
        key: "mentions",
        label: opencode_i18n::t!("rune.composer.mentions"),
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary,
        search: None,
        section,
    };
    Some((spec, rows, active))
}

/// The popover over the composer, full width, 8 points up: rows of icon, label and a muted
/// description. It appears and goes at once.
pub fn view<H: MentionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    s.mention_query()?;
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let (spec, rows, active) = prepare_view(s, p, width, list::boundary(cx))?;
    Some(popup(p, spec, rows, active.as_deref(), |s: &mut H, key, tx| s.suggest_pointed(key, tx), |s: &mut H, key, tx| s.suggest_pick(key, tx)))
}
