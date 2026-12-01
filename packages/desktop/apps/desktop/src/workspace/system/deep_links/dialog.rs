//! Folder confirmation dialog for untrusted project deep links
//! (`packages/app/src/shell/deep-links/{deep-links.tsx,prompt-preview.ts}`, `opencode#65803`, `#67170`).

use opencode_i18n::t;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{BODY, DialogSize, Fit, button, dialog_window, sized};
use rune::{Cx, Direction, El, Key, KeyEvent, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::ButtonVariant;

use super::{DeepLinkEvent, ready_servers, run};
use crate::App;

const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const FOLDER_LABEL: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);
const FOLDER_CODE: TextStyle = TextStyle::new(12.0, 500.0).mono().lh(16.0);

/// Whether the deep-link project confirmation dialog is currently shown.
pub(crate) fn asking(s: &App) -> bool {
    s.services.deep_links.asking().is_some()
}

/// Accepts the active deep-link confirmation attempt.
pub(crate) fn accept(s: &mut App, attempt: u64, tx: &mut Tx) {
    tx.instant();
    let ready = ready_servers(s);
    let effects = s
        .services
        .deep_links
        .step(DeepLinkEvent::Accepted { attempt }, |server| ready.iter().any(|r| r == server));
    let _ = run(s, effects, tx);
    // Reset focus to Cancel whenever advancing directly to a queued confirmation (`deep-links.tsx:129`, opencode#65803).
    if asking(s) {
        tx.focus("deep-link-cancel", false);
    }
}

/// Declines the active deep-link confirmation attempt.
pub(crate) fn decline(s: &mut App, attempt: u64, tx: &mut Tx) {
    tx.instant();
    let effects = s.services.deep_links.step(DeepLinkEvent::Declined { attempt }, |_| false);
    let _ = run(s, effects, tx);
    if asking(s) {
        tx.focus("deep-link-cancel", false);
    }
}

/// Declines whichever deep-link confirmation dialog is open, if any.
pub(crate) fn decline_current(s: &mut App, tx: &mut Tx) {
    if let Some((attempt, _)) = s.services.deep_links.asking() {
        decline(s, attempt, tx);
    }
}

/// Handles Escape while the deep-link confirmation dialog is open.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape && asking(s) {
        decline_current(s, tx);
        return true;
    }
    false
}

/// How many Unicode scalar values of a deep-link prompt the confirmation dialog previews
/// (`packages/app/src/shell/deep-links/prompt-preview.ts:4`, `opencode#67170`).
const PREVIEW_LENGTH: usize = 240;
/// How many lines the confirmation dialog shows before cutting with an ellipsis.
const PREVIEW_LINES: usize = 4;

fn is_bidi_formatting(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The prompt preview shown in `DialogOpenDeepLink`, stripped of bidi formatting controls and
/// capped at 240 characters and 4 lines (`prompt-preview.ts:13-26`, `opencode#67170`).
pub(crate) fn prompt_preview(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?.chars().filter(|c| !is_bidi_formatting(*c)).collect();
    let prompt = cleaned.trim();
    if prompt.is_empty() {
        return None;
    }
    let preview: String = if prompt.chars().count() > PREVIEW_LENGTH {
        prompt.chars().take(PREVIEW_LENGTH).collect::<String>().trim_end().to_owned()
    } else {
        prompt.to_owned()
    };
    let lines: Vec<&str> = preview.split('\n').collect();
    let text = if lines.len() > PREVIEW_LINES {
        lines[..PREVIEW_LINES].join("\n")
    } else {
        lines.join("\n")
    };
    let text = text.trim_end();
    Some(if text == prompt { prompt.to_owned() } else { format!("{text}\u{2026}") })
}

/// `DialogOpenDeepLink` (`packages/app/src/shell/deep-links/deep-links.tsx:96-153`, `opencode#65803`, `#67170`):
/// asks before opening a folder from an `opencode-rune://` link, showing any pre-filled prompt
/// preview with Cancel focused by default so a stray Enter can never open an untrusted folder.
pub(crate) fn dialog(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some((attempt, link)) = s.services.deep_links.asking() else {
        return vec![];
    };
    let dir = link.dir.clone();
    let prompt = prompt_preview(link.prompt.as_deref());
    let name = folder_name(&dir);
    let k = kit(p);
    // Cancel has autofocus so a link cannot open a folder on a stray Enter (`deep-links.tsx:129`).
    let cancel = button(t!("common.cancel"), ButtonVariant::Neutral)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| decline(s, attempt, tx))
        .build(k)
        .key("deep-link-cancel")
        .autofocus();
    let open_btn = button(t!("deepLink.open.button"), ButtonVariant::Contrast)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| accept(s, attempt, tx))
        .build(k)
        .key("deep-link-open");
    let title = t!("deepLink.open.title", name = name);
    let folder_badge = row()
        .key("deep-link-folder-code")
        .radius(4.0)
        .px(4.0)
        .py(2.0)
        .fill(p.text.alpha(0.08))
        .child(text(dir).font(FOLDER_CODE).color(p.text).dir(Direction::Ltr).wrap());
    let card = col()
        .key("deep-link-card")
        .role("dialog")
        .label(title.clone())
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .clip_soft(0.0)
        .modal_tx(true, move |s: &mut App, tx: &mut Tx| decline(s, attempt, tx))
        .child(
            col()
                .key("deep-link-header")
                .w_full()
                .padding(16.0)
                .gap(8.0)
                .child(text(title).font(TITLE).color(p.text).wrap().w_full())
                .child(text(t!("deepLink.open.description")).font(BODY).color(p.muted).wrap().w_full())
                .child(
                    col()
                        .key("deep-link-folder")
                        .w_full()
                        .gap(4.0)
                        .child(text(t!("deepLink.open.folder")).font(FOLDER_LABEL).color(p.faint))
                        .child(folder_badge),
                )
                .children(prompt.map(|body| {
                    col()
                        .key("deep-link-prompt")
                        .w_full()
                        .gap(4.0)
                        .child(text(t!("deepLink.open.prompt")).font(FOLDER_LABEL).color(p.faint))
                        .child(
                            el()
                                .key("deep-link-prompt-box")
                                .w_full()
                                .radius(4.0)
                                .px(8.0)
                                .py(4.0)
                                .fill(p.text.alpha(0.08))
                                .child(
                                    text(body)
                                        .key("deep-link-prompt-text")
                                        .font(BODY)
                                        .color(p.text)
                                        .dir(Direction::Auto)
                                        .wrap_anywhere()
                                        .max_lines(PREVIEW_LINES)
                                        .w_full(),
                                ),
                        )
                }))
                .child(text(t!("deepLink.open.warning")).font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(row().key("deep-link-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(open_btn));
    let card = sized(card, DialogSize::Normal, Fit::Content, dialog_window(cx, *s.zoom));
    vec![
        el().key("deep-link-scrim").absolute(0.0, 0.0).w_full().h_full().fill(p.scrim),
        el().key("deep-link-modal").absolute(0.0, 0.0).w_full().h_full().center().child(card).raise(),
    ]
}

fn folder_name(dir: &str) -> String {
    let trimmed = dir.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(dir)
        .to_owned()
}

