//! Native status view shown in `ui.officePages` / `ui.officeSheet` while the standalone
//! `opencode-office-engine` downloads, verifies, starts, or reports a retryable fault.

use opencode_ui::palette::Pal;
use rune::{El, TextStyle, col, el, row, text};

use super::engine::{EngineStatus, Fault};

const TITLE: TextStyle = TextStyle::new(13.0, 500.0).lh(20.0);
const SUBTITLE: TextStyle = TextStyle::new(12.0, 400.0).lh(18.0);
const BUTTON: TextStyle = TextStyle::new(12.0, 500.0).lh(18.0);

mod status_ops {
    use std::marker::PhantomData;

    use rune::{El, Tx};

    use crate::OfficeHost;

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: OfficeHost + 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) trait StatusOps: 'static {
        fn wire_update(&self, el: El) -> El;
        fn wire_retry(&self, el: El) -> El;
    }

    const _: Option<&dyn StatusOps> = None;

    impl<H: OfficeHost + 'static> StatusOps for Wire<H> {
        fn wire_update(&self, el: El) -> El {
            el.on_press(|app: &mut H, tx: &mut Tx| {
                tx.instant();
                app.check_for_updates();
            })
        }

        fn wire_retry(&self, el: El) -> El {
            el.on_press(|_: &mut H, tx: &mut Tx| {
                tx.instant();
                crate::registry::retry_engine();
            })
        }
    }
}

#[inline(never)]
fn view_inner(p: &Pal, status: &EngineStatus, can_update: bool, ops: &dyn status_ops::StatusOps) -> El {
    let mut body = col().key("office-engine-status").role("status").w_full().grow(1.0).min_h(0.0).padding(24.0).gap(12.0).center().fill(p.layer1);

    match status {
        EngineStatus::Idle | EngineStatus::Starting => {
            body = body.child(text(opencode_i18n::t!("rune.office.engine.starting").to_owned()).font(TITLE).color(p.text));
        }
        EngineStatus::Downloading { downloaded_bytes, total_bytes } => {
            let label = match total_bytes {
                Some(total) if *total > 0 => {
                    let dl = format!("{:.1}", *downloaded_bytes as f64 / 1_000_000.0);
                    let tot = format!("{:.1}", *total as f64 / 1_000_000.0);
                    opencode_i18n::t!("rune.office.engine.downloadingProgress", downloaded = dl.as_str(), total = tot.as_str())
                }
                _ => opencode_i18n::t!("rune.office.engine.downloading").to_owned(),
            };
            let frac = match total_bytes {
                Some(total) if *total > 0 => (*downloaded_bytes as f32 / *total as f32).clamp(0.0, 1.0),
                _ => 0.0,
            };
            let bar_w = 240.0f32;
            let bar = el()
                .key("office-download-track")
                .w(bar_w)
                .h(4.0)
                .radius(2.0)
                .fill(p.border)
                .child(el().key("office-download-fill").w((bar_w * frac).max(4.0)).h(4.0).radius(2.0).fill(p.v2.border_focus));
            body = body
                .child(text(label).font(TITLE).color(p.text))
                .child(bar)
                .child(text(opencode_i18n::t!("rune.office.engine.downloadedOnce").to_owned()).font(SUBTITLE).color(p.muted));
        }
        EngineStatus::Verifying => {
            body = body
                .child(text(opencode_i18n::t!("rune.office.engine.verifying").to_owned()).font(TITLE).color(p.text))
                .child(text(opencode_i18n::t!("rune.office.engine.verifyingDetail").to_owned()).font(SUBTITLE).color(p.muted));
        }
        EngineStatus::Failed(fault) => {
            let detail = match fault {
                Fault::Incompatible { expected, served } => {
                    opencode_i18n::t!("rune.office.engine.fault.incompatible", expected = expected, served = served)
                }
                _ => fault.to_string(),
            };
            body = body
                .child(text(opencode_i18n::t!("rune.office.engine.unavailable").to_owned()).font(TITLE).color(p.text))
                .child(text(detail).font(SUBTITLE).color(p.muted).wrap().wrap_anywhere().max_w(460.0));
            let update_btn = (can_update && matches!(fault, Fault::Incompatible { .. })).then(|| {
                let label = opencode_i18n::t!("error.page.action.checkUpdates").to_owned();
                ops.wire_update(
                    row()
                        .key("office-engine-update")
                        .role("button")
                        .label(label.clone())
                        .px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(p.bg_base)
                        .border(1.0, p.border)
                        .hover(p.hover)
                        .press(p.pressed),
                )
                .child(text(label).font(BUTTON).color(p.text))
            });
            let retry_btn = fault.retryable().then(|| {
                let retry_label = opencode_i18n::t!("rune.office.engine.retry").to_owned();
                ops.wire_retry(
                    row()
                        .key("office-engine-retry")
                        .role("button")
                        .label(retry_label.clone())
                        .px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(p.bg_base)
                        .border(1.0, p.border)
                        .hover(p.hover)
                        .press(p.pressed),
                )
                .child(text(retry_label).font(BUTTON).color(p.text))
            });
            if update_btn.is_some() || retry_btn.is_some() {
                body = body.child(row().key("office-engine-actions").gap(8.0).center_y().children(update_btn).children(retry_btn));
            }
        }
        EngineStatus::Ready => {
            body = body.child(text(opencode_i18n::t!("rune.office.engine.opening").to_owned()).font(TITLE).color(p.muted));
        }
    }

    body
}

/// Renders the lazy office engine status (download progress bar, verifying, starting, or fault + actions).
#[inline]
pub fn view<H: crate::OfficeHost + 'static>(p: &Pal, status: &EngineStatus, can_update: bool) -> El {
    view_inner(p, status, can_update, &status_ops::wire::<H>())
}
