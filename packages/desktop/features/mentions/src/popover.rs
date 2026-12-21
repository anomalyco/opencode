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
    p: &Pal,
    ink: Color,
    info: Color,
    item: &Item,
    attached: &HashMap<&str, &AttachedItem>,
) -> El {
    match item.kind {
        Kind::Attachment => attachment::row_icon(p, item.key.strip_prefix("attachment:").and_then(|id| attached.get(id)).copied(), &item.label),
        Kind::Session => icon(&SPEECH_BUBBLE, 16.0).color(ink),
        Kind::Agent => icon(&ic::BRAIN, 14.0).color(info),
        Kind::Skill => icon(&ic::POST_SKILL, 16.0).color(ink),
        Kind::File => icon(rune_theme_opencode::file_icons::file(&item.label), 16.0).color(p.text),
        Kind::Reference => icon(rune_theme_opencode::file_icons::folder(item.key.strip_prefix("reference:").unwrap_or(&item.label), false), 16.0).color(p.text),
    }
}

fn prepare_view(
    host: &dyn MentionsHost,
    width: f32,
    boundary: Option<f32>,
) -> (Spec, Rc<[Item]>, Vec<AttachedItem>) {
    let items = index::mention_items_shared(host);
    let att_count = items.iter().take_while(|i| i.kind == Kind::Attachment).count();
    let attachment_list = if att_count > 0 { host.mention_attachments() } else { Vec::new() };
    let section = (att_count > 0 && att_count < items.len())
        .then(|| (opencode_i18n::t!("ui.promptInput.attachmentsSection").to_owned(), att_count));
    let spec = Spec {
        key: "mentions",
        label: opencode_i18n::t!("rune.composer.mentions"),
        empty: opencode_i18n::t!("ui.promptInput.noMatchingItems"),
        width,
        boundary,
        search: None,
        section,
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
    let ink = if p.dark { Color::WHITE } else { Color::BLACK };
    let info = rune::color::hex(if p.dark { "#fabbff" } else { "#912a9a" }).unwrap_or(p.info);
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
                lead: Some(row_icon(p, ink, info, item, &attached_map)),
                description: Cow::Borrowed(&item.description),
                trail: ComposerRowTrailRef::None,
            }
        },
        |s: &mut H, key: &str, tx: &mut Tx| s.suggest_pointed(key, tx),
        |s: &mut H, key: &str, tx: &mut Tx| s.suggest_pick(key, tx),
    ))
}
