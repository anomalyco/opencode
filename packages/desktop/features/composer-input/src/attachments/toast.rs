//! The toast that lists the uploads in flight (`attachments/uploads.tsx` `UploadToast`): one
//! persistent toast while any file is copying, a row per file with its name, its percent and a
//! bar, and a button that cancels it. It goes when the last upload settles. It stacks with the
//! status toasts (`opencode_ui::toast`) as Sonner stacks them.

use rune::{El, Spring, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::palette::{Elevate as _, Pal};
use opencode_ui::focus::FocusExt as _;
use opencode_ui::virtual_key::with_prefixed_key;

use crate::attachments::AttachmentsHost;
use crate::attachments::uploads::Upload;

/// `upload-row-label`: 13 on the base line, -0.04 tracking; the name at 530.
const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const PERCENT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).features("\"tnum\"");

fn on_cancel_upload(host: &mut dyn AttachmentsHost, id: &str, tx: &mut Tx) {
    tx.motion(Spring::new(0.25, 0.0));
    crate::attachments::cancel_upload(host, id);
    // The last upload going keeps the composer's edge here in the toast, not in the composer:
    // carry any pinned timeline rows down with it.
    tx.follow_edge();
}

fn cancel_button_shell(p: &Pal, name: &str) -> El {
    row()
        .key("upload-row-cancel")
        .role("button")
        .label(opencode_i18n::t!("prompt.toast.uploading.cancelFile", filename = name.to_owned()))
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        // `cursor: pointer` (`attachments.css:85`), which Desktop's cursor reset does not name.
        .cursor(rune::Cursor::Pointer)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .help(opencode_i18n::t!("prompt.toast.uploading.cancelFile", filename = name.to_owned()))
        .hover_group()
        .child(icon(&ic::OUTLINE_XMARK, 12.0).color(p.icon_muted))
        .child(icon(&ic::OUTLINE_XMARK, 12.0).color(p.icon).absolute(4.0, 4.0).group_opacity(0.0, 1.0))
}

/// `upload-row`: the name and percent over the bar and its cancel, 4 apart; 8 more above every
/// row after the first.
fn upload_row_shell(p: &Pal, u: &Upload, after: bool, cancel: El) -> El {
    let percent = u.percent();
    let label = row()
        .key("upload-row-label")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(u.name.clone()).key("upload-row-name").font(NAME).color(p.text).truncate().shrink().min_w(0.0))
        .child(el().grow(1.0))
        .child(text(opencode_i18n::t!("prompt.toast.uploading.percent", percent = percent)).key("upload-row-percent").font(PERCENT).color(p.muted));
    // `upload-progress`: 4 tall, round, `bg-layer-02`; its bar `icon-base`, its width moving
    // over 160 ms ease-out.
    let bar = el()
        .key("upload-progress-bar")
        .h_full()
        .w_frac(percent.min(100) as f32 / 100.0)
        .radius(2.0)
        .fill(p.icon)
        .motion(Spring::new(0.16, 0.0));
    let track = el()
        .key("upload-progress")
        .role("progressbar")
        .label(u.name.clone())
        .grow(1.0)
        .h(4.0)
        .radius(2.0)
        .clip_soft(0.0)
        .fill(p.layer2)
        .child(bar);
    let track_row = row().key("upload-row-track").w_full().gap(8.0).center_y().child(track).child(cancel);
    with_prefixed_key("upload-row-", &u.id, |k| col().key(k))
        .w_full()
        .gap(4.0)
        .mt(if after { 8.0 } else { 0.0 })
        .child(label)
        .child(track_row)
}

fn card_shell(p: &Pal, content_shows: bool, rows: Vec<El>) -> El {
    let content = col()
        .key("upload-toast-content")
        .w_full()
        .gap(4.0)
        .opacity(if content_shows { 1.0 } else { 0.0 })
        .opacity_motion(rune::Anim::new(rune::Curve::tween(rune_kit::toast_stack::CONTENT_FADE_SECS, rune::Easing::EASE)))
        .children(rows);
    let base = col()
        .role("status")
        .padding(12.0)
        .radius(8.0)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .child(content);
    if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Popover)
    } else {
        base.fill(p.layer1).elevate(p.floating)
    }
}

/// The upload toast's card, which `opencode_ui::toast::view` places in the stack; its rows hide
/// while it's behind the front toast of a collapsed stack.
pub fn card<H: AttachmentsHost + 'static>(s: &H, p: &Pal, content_shows: bool) -> El {
    let rows = s
        .attach_ref()
        .uploads
        .list()
        .iter()
        .enumerate()
        .map(|(i, u)| {
            let id = u.id.clone();
            let cancel = cancel_button_shell(p, &u.name)
                .on_press(move |s: &mut H, tx: &mut Tx| on_cancel_upload(s, &id, tx));
            upload_row_shell(p, u, i > 0, cancel)
        })
        .collect();
    card_shell(p, content_shows, rows).on_background_press(|_: &mut H| {})
}
