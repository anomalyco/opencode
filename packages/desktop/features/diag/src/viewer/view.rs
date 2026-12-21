//! Modal drawer UI hosting [`rune::rewind::capture::viewer::CaptureViewer`] inside Desktop's
//! standard `DialogSize::XLarge` preset (`opencode_ui::widgets::sized_modal`).

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

use opencode_i18n::t;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::widgets::status_row;
use opencode_ui::widgets::{
    BODY, DIALOG_CLOSE, DialogSize, Fit, button, dialog_window, sized_modal,
};
use rune::{Cx, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant};
use rune_theme_opencode::icons as ic;

use super::super::host::DiagHost;
use super::machine::CaptureDrawerState;
#[cfg(not(target_arch = "wasm32"))]
use super::machine::OpenContent;
use super::viewer_lens;

const MONO_LABEL: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(18.0);

trait ViewerOps {
    fn window_size(&self, zoom: f32) -> [f32; 2];
    fn wire_modal_close(&self, card: El) -> El;
    #[cfg(not(target_arch = "wasm32"))]
    fn wire_drop(&self, card: El) -> El;
    #[cfg(not(target_arch = "wasm32"))]
    fn wire_open_picker(&self, btn: Button) -> Button;
    fn wire_close_button(&self, btn: Button) -> Button;
    fn wire_close_el(&self, btn: El) -> El;
    fn render_viewer(&self, viewer: &rune::rewind::capture::viewer::CaptureViewer) -> El;
}

const _: Option<&dyn ViewerOps> = None;

struct HostViewerOps<'a, H> {
    cx: &'a Cx<H>,
}

impl<H: DiagHost + 'static> ViewerOps for HostViewerOps<'_, H> {
    fn window_size(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.cx, zoom)
    }

    fn wire_modal_close(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| super::close(s, tx))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wire_drop(&self, card: El) -> El {
        card.on_drop_files(|s: &mut H, paths: &[PathBuf], tx: &mut Tx| {
            super::on_drop_files(s, paths, tx);
        })
        .accepts_drag(|s: &H, paths: &[PathBuf]| super::is_single_external_runecap_for(s, paths))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wire_open_picker(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::open_picker(s, tx))
    }

    fn wire_close_button(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::close(s, tx))
    }

    fn wire_close_el(&self, btn: El) -> El {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::close(s, tx))
    }

    fn render_viewer(&self, viewer: &rune::rewind::capture::viewer::CaptureViewer) -> El {
        viewer.view::<H>(viewer_lens)
    }
}

/// Renders the offline `.runecap` viewer modal when open, loading, or showing a load failure.
pub fn layer<H: DiagHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    layer_inner(s, &HostViewerOps { cx }, p)
}

#[inline(never)]
fn layer_inner(s: &dyn DiagHost, ops: &dyn ViewerOps, p: &Pal) -> Vec<El> {
    let slot = s.viewer();
    let (source_label, body) = match &slot.state {
        CaptureDrawerState::Closed => return Vec::new(),
        #[cfg(not(target_arch = "wasm32"))]
        CaptureDrawerState::Picking(picking) => match picking.previous.as_deref() {
            None => return Vec::new(),
            Some(OpenContent::Open {
                source_label,
                viewer,
            }) => (source_label.as_str(), viewer_body(s, ops, p, viewer)),
            Some(OpenContent::Failed {
                source_label,
                message,
            }) => (
                source_label.as_str(),
                failed_body(ops, p, source_label, message),
            ),
        },
        #[cfg(not(target_arch = "wasm32"))]
        CaptureDrawerState::Loading(loading) => (
            loading.source_label.as_str(),
            loading_body(p, &loading.source_label),
        ),
        CaptureDrawerState::Open(open) => {
            (open.source_label.as_str(), viewer_body(s, ops, p, &open.viewer))
        }
        CaptureDrawerState::Failed(failed) => (
            failed.source_label.as_str(),
            failed_body(ops, p, &failed.source_label, &failed.message),
        ),
    };

    // The clip goes on a child: on the card it would clip the card's own shadow and outer ring.
    let inner = col()
        .w_full()
        .h_full()
        .clip_rounded(12.0)
        .child(header(ops, p, source_label))
        .child(body);
    let card = ops
        .wire_modal_close(
            col()
                .key("diag-viewer-card")
                .role("dialog")
                .label_static(t!("rune.diagViewer.title"))
                .w_full()
                .h_full()
                .radius(12.0)
                .fill(p.bg_base)
                .elevate(p.overlay),
        )
        .child(inner);

    #[cfg(not(target_arch = "wasm32"))]
    let card = ops.wire_drop(card);

    sized_modal(
        "diag-capture-viewer",
        p,
        DialogSize::XLarge,
        Fit::Fixed,
        ops.window_size(s.zoom()),
        card,
    )
}

#[inline(never)]
fn header(ops: &dyn ViewerOps, p: &Pal, source_label: &str) -> El {
    let mut bar = row()
        .key("diag-viewer-header")
        .w_full()
        .h(44.0)
        .px(16.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 0.5, 0.0], p.border_muted)
        .child(text(t!("rune.diagViewer.title")).font(TITLE).color(p.text));
    if !source_label.is_empty() {
        bar = bar.child(
            text(source_label.to_owned())
                .font(MONO_LABEL)
                .color(p.muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    bar = bar.child(spacer());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let k = &kit(p);
        let open_btn = ops
            .wire_open_picker(button(t!("rune.diagViewer.openAnother"), ButtonVariant::Ghost))
            .build(k)
            .key("diag-viewer-open");
        bar = bar.child(open_btn);
    }
    let close_btn = ops
        .wire_close_el(
            el().key("diag-viewer-close")
                .role("button")
                .label_static(t!("common.close"))
                .size(28.0, 28.0)
                .center()
                .radius(6.0)
                .hover(p.hover)
                .focus_inset(p),
        )
        .child(icon(&DIALOG_CLOSE, 14.0).color(p.icon_muted));
    bar.child(close_btn)
}

#[inline(never)]
fn viewer_body(
    s: &dyn DiagHost,
    ops: &dyn ViewerOps,
    p: &Pal,
    viewer: &rune::rewind::capture::viewer::CaptureViewer,
) -> El {
    let mut body = col()
        .key("diag-viewer-body")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .clip_soft(0.0);
    if let Some(notice) = zero_frames_notice(s, p, viewer) {
        body = body.child(notice);
    }
    body.child(
        el().key("diag-viewer-stage-host")
            .grow(1.0)
            .shrink()
            .w_full()
            .min_h(0.0)
            .child(ops.render_viewer(viewer)),
    )
}

fn zero_frames_notice(
    s: &dyn DiagHost,
    p: &Pal,
    viewer: &rune::rewind::capture::viewer::CaptureViewer,
) -> Option<El> {
    let loaded = viewer.loaded()?;
    if !loaded.analysis.is_rewind_disabled() {
        return None;
    }
    let nodes = loaded.analysis.runecap().semantic.nodes.len();
    let message = if !s.record_glitches() {
        t!("rune.diagViewer.zeroFramesRewindOff", nodes = nodes)
    } else {
        t!("rune.diagViewer.zeroFramesRecorded", nodes = nodes)
    };
    Some(
        row()
            .key("diag-viewer-zero-frames")
            .role("status")
            .w_full()
            .px(16.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .shrink_by(0.0)
            .fill(p.layer1)
            .border_sides([0.0, 0.0, 0.5, 0.0], p.border_muted)
            .child(icon(&ic::WARNING, 14.0).color(p.icon_muted).shrink_by(0.0))
            .child(
                text(message)
                    .font(BODY)
                    .color(p.muted)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .wrap(),
            ),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn loading_body(p: &Pal, source_label: &str) -> El {
    let mut body = col()
        .key("diag-viewer-loading-body")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .center()
        .gap(8.0)
        .px(24.0)
        .child(status_row(
            p,
            "diag-viewer-loading",
            t!("rune.diagViewer.loading"),
        ));
    if !source_label.is_empty() {
        body = body.child(
            text(source_label.to_owned())
                .font(MONO_LABEL)
                .color(p.muted)
                .truncate(),
        );
    }
    body
}

#[inline(never)]
fn failed_body(ops: &dyn ViewerOps, p: &Pal, source_label: &str, message: &str) -> El {
    let k = &kit(p);
    let mut actions = row()
        .key("diag-viewer-failed-actions")
        .pt(8.0)
        .gap(8.0)
        .center_y();
    #[cfg(not(target_arch = "wasm32"))]
    {
        actions = actions.child(
            ops.wire_open_picker(button(t!("rune.diagViewer.openAnother"), ButtonVariant::Submit))
                .build(k)
                .key("diag-viewer-retry-open"),
        );
    }
    actions = actions.child(
        ops.wire_close_button(button(t!("common.close"), ButtonVariant::Ghost))
            .build(k)
            .key("diag-viewer-failed-close"),
    );

    let mut body = col()
        .key("diag-viewer-failed-body")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .center()
        .gap(8.0)
        .px(24.0)
        .child(icon(&ic::WARNING, 24.0).color(p.danger))
        .child(
            text(t!("rune.diagViewer.failedTitle"))
                .font(TITLE)
                .color(p.text),
        );
    if !source_label.is_empty() {
        body = body.child(
            text(source_label.to_owned())
                .font(MONO_LABEL)
                .color(p.muted)
                .truncate(),
        );
    }
    body.child(text(message.to_owned()).font(BODY).color(p.muted).wrap())
        .child(actions)
}
