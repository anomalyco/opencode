//! Delete automation confirmation dialog (packages/app/src/automations/route.tsx:confirmDelete).

#[cfg(target_arch = "wasm32")]
use std::any::Any;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{
    BODY, DialogKind, DialogSize, Fit, button, danger_surface, dialog_card, dialog_window,
    sized_modal,
};
use rune::{Cx, El, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant};

use super::{AutomationsHost, DeleteModal};

trait DeleteDialogOps {
    fn wire_cancel(&self, btn: Button) -> Button;
    fn wire_confirm(&self, btn: Button, key: String, server: ServerKey, id: String) -> Button;
    fn wire_modal(&self, card: El) -> El;
    fn window(&self, zoom: f32) -> [f32; 2];
}

const _: Option<&dyn DeleteDialogOps> = None;

struct HostDeleteDialog<'a, H>(&'a Cx<H>);

#[cfg(not(target_arch = "wasm32"))]
impl<H: AutomationsHost + 'static> DeleteDialogOps for HostDeleteDialog<'_, H> {
    fn wire_cancel(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| { super::cancel_delete(s, tx); tx.animated(); })
    }

    fn wire_confirm(&self, btn: Button, key: String, server: ServerKey, id: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| { super::confirm_delete(s, &key, &server, &id, tx); tx.animated(); })
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| { super::cancel_delete(s, tx); tx.animated(); })
    }

    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> DeleteDialogOps for HostDeleteDialog<'_, H> {
    fn wire_cancel(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| {
            super::inspector_bridge::with_host_mut(s, |h| {
                super::inspector_bridge::cancel_delete(h, tx);
            });
            tx.animated();
        })
    }

    fn wire_confirm(&self, btn: Button, key: String, server: ServerKey, id: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            super::inspector_bridge::with_host_mut(s, |h| {
                super::inspector_bridge::confirm_delete(h, &key, &server, &id, tx);
            });
            tx.animated();
        })
    }

    fn wire_modal(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| {
            super::inspector_bridge::with_host_mut(s, |h| {
                super::inspector_bridge::cancel_delete(h, tx);
            });
            tx.animated();
        })
    }

    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    view_inner(s, p, &HostDeleteDialog(cx))
}

/// Renders the delete confirmation modal, or a compact loading/retry dialog while the
/// `automations_inspector` chunk loads.
#[cfg(target_arch = "wasm32")]
pub fn view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    super::inspector_bridge::delete_dialog_view(s, p, cx)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn view_any<H: 'static>(host: &dyn Any, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(s) = super::inspector_bridge::as_host(host) else {
        return Vec::new();
    };
    view_inner(s, p, &HostDeleteDialog(cx))
}

#[inline(never)]
fn view_inner(s: &dyn AutomationsHost, p: &Pal, ops: &dyn DeleteDialogOps) -> Vec<El> {
    let DeleteModal::Confirm { key, server, id, name } = &s.automations().delete_modal else {
        return vec![];
    };
    let (key, server, id, name) = (key.clone(), server.clone(), id.clone(), name.clone());
    let k = &kit(p);
    let cancel = ops
        .wire_cancel(button(t!("common.cancel"), ButtonVariant::Ghost))
        .build(k)
        .key("auto-delete-cancel")
        .autofocus();
    let delete = ops
        .wire_confirm(button(t!("automations.delete.button"), ButtonVariant::Danger), key, server, id)
        .build(k)
        .key("auto-delete-confirm");
    let delete = danger_surface(p, delete);
    let card = ops
        .wire_modal(
            dialog_card(p, DialogKind::Form)
                .key("auto-delete-card")
                .role("dialog")
                .label_static(t!("automations.delete.title"))
                .clip_soft(0.0),
        )
        .child(
            col()
                .key("auto-delete-header")
                .w_full()
                .padding(16.0)
                .gap(4.0)
                .child(text(t!("automations.delete.title")).font(TITLE).color(p.text))
                .child(text(t!("automations.delete.confirm", name = name)).font(BODY).color(p.muted).wrap().w_full()),
        )
        .child(row().key("auto-delete-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(delete));
    sized_modal("auto-delete-dialog", p, DialogSize::Normal, Fit::Content, ops.window(s.zoom()), card)
}
