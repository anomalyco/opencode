//! Build the mention popover and its suggestion rows.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use opencode_ui::popover::{ComposerPopupRowRef, ComposerRowTrailRef};
use opencode_ui::style::SESSION as SPEECH_BUBBLE;
use rune::{Color, Cx, El, Tx, icon};
use rune_theme_opencode::icons as ic;

use crate::list::{self, Spec, popup_with};
use crate::{AttachedItem, Item, Kind, MentionsHost, attachment, index};

/// A row's mark (`editor.tsx:1916-1943`): 16 pt attachment preview/icon, `comment` (session) and
/// `post-skill` (skill), 14 pt `brain` (`size="small"`, `icon-info-active`), 16 pt file/folder.
fn row_icon(
    host: &dyn MentionsHost,
    p: &Pal,
    ink: Color,
    info: Color,
    item: &Item,
    attached: &HashMap<&str, &AttachedItem>,
) -> El {
    match item.kind {
        Kind::Attachment => attachment::row_icon(p, item.key.strip_prefix("attachment:").and_then(|id| attached.get(id)).copied(), &item.label),
        Kind::Project => host.project_image(&item.description, p.dark)
            .map(|pixels| rune::el().size(16.0, 16.0).pixels_fit(&pixels, rune::SurfaceFit::Fit))
            .unwrap_or_else(|| icon(&ic::FOLDER, 16.0).color(ink)),
        Kind::Model | Kind::SubagentModel => {
            let (provider, id) = item.description.split_once('/').unwrap_or_default();
            let mark = opencode_ui::provider_mark::icon_for(provider, None, Some(id))
                .unwrap_or(&opencode_ui::provider_mark::CUSTOM);
            icon(mark, 16.0).color(ink)
        }
        Kind::Session => icon(&SPEECH_BUBBLE, 16.0).color(ink),
        Kind::Agent => icon(&ic::BRAIN, 14.0).color(info),
        Kind::Skill => icon(&ic::POST_SKILL, 16.0).color(ink),
        Kind::File => icon(rune_theme_opencode::file_icons::file(&item.label), 16.0).color(p.text),
        Kind::Reference => icon(rune_theme_opencode::file_icons::folder(item.key.strip_prefix("reference:").unwrap_or(&item.label), false), 16.0).color(p.text),
    }
}

fn heading(item: &Item) -> &'static str {
    use opencode_i18n::t;
    match item.kind {
        Kind::Attachment => t!("ui.promptInput.attachmentsSection"),
        Kind::Skill => t!("plugin.details.skills"),
        Kind::Agent => t!("rune.composer.mention.agents"),
        Kind::Session => t!("sidebar.sessions"),
        Kind::Reference => t!("rune.composer.mention.references"),
        Kind::File if item.recent => t!("rune.composer.mention.recent"),
        Kind::File => t!("palette.group.files"),
        Kind::Project => t!("palette.group.projects"),
        Kind::Model | Kind::SubagentModel => t!("settings.models.title"),
    }
}

fn prepare_view(
    host: &dyn MentionsHost,
    width: f32,
    boundary: Option<f32>,
) -> (Spec, Rc<[Item]>, Vec<AttachedItem>) {
    let items = index::popover_items_shared(host);
    let att_count = items.iter().take_while(|i| i.kind == Kind::Attachment).count();
    let attachment_list = if att_count > 0 { host.mention_attachments() } else { Vec::new() };
    let mut headers = Vec::new();
    if host.catalog_stamp().is_some() {
        for (idx, item) in items.iter().enumerate() {
            if idx == 0 || (item.kind, item.recent) != (items[idx - 1].kind, items[idx - 1].recent) {
                headers.push((idx, heading(item)));
            }
        }
    }
    let section = (headers.is_empty() && att_count > 0 && att_count < items.len())
        .then(|| (opencode_i18n::t!("ui.promptInput.attachmentsSection").to_owned(), att_count));
    let spec = Spec {
        key: "mentions",
        label: opencode_i18n::t!("rune.composer.mentions"),
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary,
        search: None,
        section,
        headers,
    };
    (spec, items, attachment_list)
}

/// The popover over the composer, full width, 8 points up: rows of icon, label and a muted
/// description. It appears and goes at once.
pub fn view<H: MentionsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Option<El> {
    s.mention_query()?;
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let (spec, items, attachments) = prepare_view(s, width, list::boundary(cx));
    let items_ref = items.as_ref();
    let active = s.mention_active();
    let attached_map: HashMap<&str, &AttachedItem> =
        attachments.iter().map(|a| (a.id.as_str(), a)).collect();
    let ink = p.icon;
    let info = if opencode_ui::glass::is_active() {
        p.accent
    } else {
        rune::color::hex(if p.dark { "#fabbff" } else { "#912a9a" }).unwrap_or(p.info)
    };
    Some(popup_with(
        p,
        spec,
        items_ref.len(),
        |idx| active == Some(items_ref[idx].key.as_str()),
        |idx| {
            let item = &items_ref[idx];
            ComposerPopupRowRef {
                id: &item.key,
                key: Cow::Owned(format!("mention-{}", item.key)),
                label: Cow::Borrowed(&item.label),
                lead: Some(row_icon(s, p, ink, info, item, &attached_map)),
                description: Cow::Borrowed(&item.description),
                trail: ComposerRowTrailRef::None,
            }
        },
        |s: &mut H, key: &str, tx: &mut Tx| s.suggest_pointed(key, tx),
        |s: &mut H, key: &str, tx: &mut Tx| s.suggest_pick(key, tx),
    ))
}
