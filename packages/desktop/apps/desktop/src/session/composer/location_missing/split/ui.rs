//! Visible `LazyView` loading/failure placeholders and Retry/Reload prompts for the split `wasm32`
//! `composer_guards` chunk (`location_missing`, `go_limit`, `free_limit`, `composer::secrets`, and
//! `deep_links`).

#![deny(unsafe_code)]

use std::cell::Cell;

use opencode_i18n::t;
use opencode_ui::palette::{Elevate, Pal, kit};
use opencode_ui::style::{COMPOSER_RADIUS, composer_fill, dock_w};
use opencode_ui::widgets::{
    BODY, BODY_MED, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal,
};
use rune::lazy::{LazyError, LazyState, LazyView};
use rune::split::SplitError;
use rune::{Cx, El, Tracked, Tx, col, el, row, text};
use rune_kit::ButtonVariant;

use super::ComposerGuardsSplit;
use super::lazy::{dismiss_go_limit, retry_load};
use super::pending::SURFACE_NAME;
use crate::App;
use crate::surfaces::split::{LoadPhase, reload_browser_page, skeleton_bar, toast_load_failure};

#[derive(Clone, Copy)]
pub(super) enum ErrKind {
    Stale,
    TimedOut,
    Other,
}

impl ErrKind {
    fn from_lazy(err: &LazyError<SplitError>) -> Self {
        match err {
            LazyError::Load(SplitError::Stale { .. }) => Self::Stale,
            LazyError::TimedOut => Self::TimedOut,
            LazyError::Load(_) => Self::Other,
        }
    }
}

#[derive(Clone, Copy)]
struct FailedSpec {
    label: &'static str,
    fail_key: &'static str,
    reload_key: &'static str,
    retry_key: &'static str,
    dismiss: Option<(&'static str, &'static str, fn(&mut App, &mut Tx))>,
}

/// Synced snapshot for `free_limit::panel(p: &Pal)`, whose public signature omits `&App`.
#[derive(Clone, Copy)]
pub(super) enum FreeLimitUi {
    Loading,
    Failed { stale: bool, timed_out: bool },
    Ready(fn(&Pal) -> El),
}

fn same_free_limit_ui(a: FreeLimitUi, b: FreeLimitUi) -> bool {
    match (a, b) {
        (FreeLimitUi::Loading, FreeLimitUi::Loading)
        | (FreeLimitUi::Ready(_), FreeLimitUi::Ready(_)) => true,
        (
            FreeLimitUi::Failed { stale: s1, timed_out: t1 },
            FreeLimitUi::Failed { stale: s2, timed_out: t2 },
        ) => s1 == s2 && t1 == t2,
        _ => false,
    }
}

thread_local! {
    static FREE_LIMIT_GEN: Tracked<()> = Tracked::new(());
    static FREE_LIMIT_UI: Cell<FreeLimitUi> = const { Cell::new(FreeLimitUi::Loading) };
}

pub(super) fn free_limit_ui_from_slot(st: &ComposerGuardsSplit) -> FreeLimitUi {
    if st.phase == LoadPhase::Initialized
        && let Some(m) = st.slot.value().copied()
    {
        return FreeLimitUi::Ready(m.free_limit_panel);
    }
    if let LazyState::Failed(err) = st.slot.state() {
        let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
        let timed_out = matches!(err, LazyError::TimedOut);
        if !st.phase.is_requested() || stale {
            return FreeLimitUi::Failed { stale, timed_out };
        }
    }
    if let LoadPhase::Failed { stale } = st.phase {
        return FreeLimitUi::Failed { stale, timed_out: false };
    }
    FreeLimitUi::Loading
}

pub(super) fn set_free_limit_ui(next: FreeLimitUi) {
    let changed = FREE_LIMIT_UI.with(|cell| {
        if same_free_limit_ui(cell.get(), next) {
            return false;
        }
        cell.set(next);
        true
    });
    if changed {
        FREE_LIMIT_GEN.with(Tracked::touch);
    }
}

fn skeleton_lines(p: &Pal, key: &'static str, w1: f32, w2: f32, pad: f32) -> El {
    col()
        .key(key)
        .w_full()
        .padding(pad)
        .gap(8.0)
        .child(skeleton_bar(p, w1, 12.0, 0.7))
        .child(skeleton_bar(p, w2, 10.0, 0.42))
}

fn failed_body(p: &Pal, kind: ErrKind, spec: FailedSpec, pad: f32) -> El {
    let title = match kind {
        ErrKind::Stale => "A new version is available".to_owned(),
        ErrKind::TimedOut | ErrKind::Other => format!("Couldn't load {}", spec.label),
    };
    let detail = match kind {
        ErrKind::Stale => format!("Reload the page to open {} with the latest build.", spec.label),
        ErrKind::TimedOut => "Loading timed out. Check your connection and try again.".to_owned(),
        ErrKind::Other => "Check your connection and try again.".to_owned(),
    };
    let k = &kit(p);
    let primary = match kind {
        ErrKind::Stale => button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() {
                    toast_load_failure(s, SURFACE_NAME, true);
                }
            })
            .build(k)
            .key(spec.reload_key),
        ErrKind::TimedOut | ErrKind::Other => button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                retry_load(s, tx);
            })
            .build(k)
            .key(spec.retry_key),
    };
    let secondary = spec.dismiss.map(|(label, key, on_dismiss)| {
        button(label, ButtonVariant::Neutral)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                on_dismiss(s, tx);
            })
            .build(k)
            .key(key)
    });
    col()
        .key(spec.fail_key)
        .w_full()
        .padding(pad)
        .gap(8.0)
        .child(text(title).font(BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).children(secondary))
}

pub(super) fn location_panel(split: &ComposerGuardsSplit, p: &Pal, is_draft: bool) -> El {
    let title = if is_draft {
        t!("home.project.missing.title")
    } else {
        t!("session.location.unavailable")
    };
    let key = if is_draft { "draft-location-missing" } else { "session-location-missing" };
    let spec = FailedSpec {
        label: "location recovery",
        fail_key: "location-split-failed",
        reload_key: "location-split-reload",
        retry_key: "location-split-retry",
        dismiss: None,
    };
    let body = LazyView::new(&split.slot)
        .region("location-split-region", title)
        .region_role("group")
        .placeholder(|| skeleton_lines(p, "location-split-skeleton", 180.0, 260.0, 4.0))
        .failed(|err| failed_body(p, ErrKind::from_lazy(err), spec, 4.0))
        .ready(|_| skeleton_lines(p, "location-split-skeleton", 180.0, 260.0, 4.0))
        .finish()
        .w_full();
    col()
        .key(key)
        .role("group")
        .label_static(title)
        .w_full()
        .max_w(dock_w())
        .padding(12.0)
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .child(body)
}

pub(super) fn go_limit_tray(split: &ComposerGuardsSplit, p: &Pal) -> El {
    let title = t!("session.goLimit.title");
    let spec = FailedSpec {
        label: "usage limit notice",
        fail_key: "go-limit-split-failed",
        reload_key: "go-limit-split-reload",
        retry_key: "go-limit-split-retry",
        dismiss: Some((t!("common.dismiss"), "go-limit-split-dismiss", |s, _tx| dismiss_go_limit(s))),
    };
    let body = LazyView::new(&split.slot)
        .region("go-limit-split-region", title)
        .region_role("status")
        .placeholder(|| skeleton_lines(p, "go-limit-split-skeleton", 160.0, 220.0, 2.0))
        .failed(|err| failed_body(p, ErrKind::from_lazy(err), spec, 2.0))
        .ready(|_| skeleton_lines(p, "go-limit-split-skeleton", 160.0, 220.0, 2.0))
        .finish()
        .w_full();
    col()
        .key("session-go-limit-tray")
        .role("status")
        .label_static(title)
        .w_full()
        .max_w(dock_w())
        .mb(-12.0)
        .px(12.0)
        .pt(8.0)
        .pb(20.0)
        .radius(10.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(p.border))
        .child(body)
}

pub(super) fn free_limit_panel(p: &Pal) -> El {
    FREE_LIMIT_GEN.with(|g| Tracked::token(g).record());
    let state = FREE_LIMIT_UI.with(Cell::get);
    let inner = match state {
        FreeLimitUi::Ready(render) => return render(p),
        FreeLimitUi::Loading => col()
            .key("free-limit-split-skeleton")
            .w_full()
            .gap(6.0)
            .child(text(t!("session.freeLimit.title")).font(BODY_MED).color(p.text))
            .child(skeleton_bar(p, 240.0, 10.0, 0.45)),
        FreeLimitUi::Failed { stale, timed_out } => {
            let kind = if stale {
                ErrKind::Stale
            } else if timed_out {
                ErrKind::TimedOut
            } else {
                ErrKind::Other
            };
            let spec = FailedSpec {
                label: "free limit notice",
                fail_key: "free-limit-split-failed",
                reload_key: "free-limit-split-reload",
                retry_key: "free-limit-split-retry",
                dismiss: None,
            };
            failed_body(p, kind, spec, 2.0)
        }
    };
    col()
        .key("session-free-limit")
        .role("status")
        .label_static(t!("session.freeLimit.title"))
        .w_full()
        .max_w(dock_w())
        .corners([COMPOSER_RADIUS; 4])
        .box_shadow(Pal::ring_out(p.bg_base))
        .fill(composer_fill(p))
        .elevate(p.raised)
        .padding(12.0)
        .child(inner)
}

pub(super) fn secrets_bar(split: &ComposerGuardsSplit, p: &Pal) -> El {
    let title = t!("settings.secrets.action.add");
    let spec = FailedSpec {
        label: "secret editor",
        fail_key: "secrets-split-failed",
        reload_key: "secrets-split-reload",
        retry_key: "secrets-split-retry",
        dismiss: Some((t!("common.close"), "secrets-split-close", |s, tx| {
            crate::session::composer::secrets::cancel(s, tx);
        })),
    };
    let body = LazyView::new(&split.slot)
        .region("secrets-split-region", title)
        .region_role("group")
        .placeholder(|| skeleton_lines(p, "secrets-split-skeleton", 140.0, 220.0, 10.0))
        .failed(|err| failed_body(p, ErrKind::from_lazy(err), spec, 10.0))
        .ready(|_| skeleton_lines(p, "secrets-split-skeleton", 140.0, 220.0, 10.0))
        .finish()
        .w_full();
    el().key("composer-secret-bar")
        .w_full()
        .px(8.0)
        .pt(8.0)
        .child(
            col()
                .w_full()
                .radius(8.0)
                .fill(p.layer1)
                .border(0.5, p.border_muted)
                .child(body),
        )
}

pub(super) fn secrets_chips(split: &ComposerGuardsSplit, p: &Pal, count: usize) -> Vec<El> {
    let title = t!("settings.secrets.title");
    let spec = FailedSpec {
        label: "attached secrets",
        fail_key: "secrets-chips-split-failed",
        reload_key: "secrets-chips-split-reload",
        retry_key: "secrets-chips-split-retry",
        dismiss: None,
    };
    let width = (84.0 + (count.min(4) as f32) * 16.0).min(160.0);
    let body = LazyView::new(&split.slot)
        .region("secrets-chips-split-region", title)
        .region_role("group")
        .placeholder(|| skeleton_bar(p, width, 24.0, 0.45))
        .failed(|err| failed_body(p, ErrKind::from_lazy(err), spec, 8.0))
        .ready(|_| skeleton_bar(p, width, 24.0, 0.45))
        .finish();
    vec![el().key("composer-secret-chips-loading").self_start().radius(6.0).child(body)]
}

pub(super) fn deep_link_dialog(
    s: &App,
    split: &ComposerGuardsSplit,
    p: &Pal,
    cx: &Cx<App>,
) -> Vec<El> {
    let title = t!("deepLink.open.button");
    let spec = FailedSpec {
        label: "link confirmation",
        fail_key: "deep-link-split-failed",
        reload_key: "deep-link-split-reload",
        retry_key: "deep-link-split-retry",
        dismiss: Some((t!("common.cancel"), "deep-link-split-cancel", |s, tx| {
            crate::deep_links::decline_current(s, tx);
        })),
    };
    let body = LazyView::new(&split.slot)
        .region("deep-link-split-region", title)
        .region_role("group")
        .placeholder(|| skeleton_lines(p, "deep-link-split-skeleton", 180.0, 260.0, 16.0))
        .failed(|err| failed_body(p, ErrKind::from_lazy(err), spec, 16.0))
        .ready(|_| skeleton_lines(p, "deep-link-split-skeleton", 180.0, 260.0, 16.0))
        .finish()
        .w_full();
    let card = dialog_card(p, DialogKind::Form)
        .key("deep-link-card")
        .role("dialog")
        .label_static(title)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| {
            tx.instant();
            crate::deep_links::decline_current(s, tx);
        })
        .child(body);
    sized_modal(
        "deep-link",
        p,
        DialogSize::Normal,
        Fit::Content,
        dialog_window(cx, s.effective_zoom()),
        card,
    )
}
