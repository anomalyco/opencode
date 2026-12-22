//! Thin `wasm32` forwarders for `manage` and `manage_ui` inside `pickers_overlay`.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-pickers` does not declare a
//! split-web build cfg. Native builds bypass this module completely. Manage models now loads with
//! `pickers_overlay` (or synchronously before Frame 0 on unsplit web builds), so the host installs
//! the seven erased [`PickerHost`] callbacks once via [`install_for`] while the remaining helpers
//! forward directly to their crate-local implementations.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;

use opencode_kit::model::{FreeSplit, Model};
use opencode_ui::palette::Pal;
use opencode_ui::popover as pop;
use rune::{El, Icon, Tx, el};
use rune_knobs::Knobs;

use crate::{ModelAction, PickerHost, Pickers, host, mark, order, search};

type MenuCloseFn = fn(&mut Pickers, &mut Tx);

#[derive(Clone, Copy)]
struct HostOps {
    pickers: fn(&dyn Any) -> Option<&Pickers>,
    pickers_mut: fn(&mut dyn Any) -> Option<&mut Pickers>,
    knobs: fn(&dyn Any) -> Option<&Knobs>,
    model_actions: fn(&dyn Any) -> Vec<ModelAction>,
    run_model_action: fn(&mut dyn Any, ModelAction, &mut Tx),
    wire_search_edit: fn(El) -> El,
    menu_scrim: fn(String, MenuCloseFn) -> El,
}

thread_local! {
    static HOST_OPS: Cell<Option<HostOps>> = const { Cell::new(None) };
}

fn pickers_impl<H: PickerHost>(host: &dyn Any) -> Option<&Pickers> {
    host.downcast_ref::<H>().map(<H as PickerHost>::pickers)
}

fn pickers_mut_impl<H: PickerHost>(host: &mut dyn Any) -> Option<&mut Pickers> {
    host.downcast_mut::<H>().map(<H as PickerHost>::pickers_mut)
}

fn knobs_impl<H: PickerHost>(host: &dyn Any) -> Option<&Knobs> {
    host.downcast_ref::<H>().map(<H as PickerHost>::knobs)
}

fn model_actions_impl<H: PickerHost>(host: &dyn Any) -> Vec<ModelAction> {
    match host.downcast_ref::<H>() {
        Some(s) => s.picker_model_actions(),
        None => Vec::new(),
    }
}

fn run_model_action_impl<H: PickerHost>(host: &mut dyn Any, action: ModelAction, tx: &mut Tx) {
    if let Some(s) = host.downcast_mut::<H>() {
        s.picker_model_action(action, tx);
    }
}

fn wire_search_edit_impl<H: PickerHost>(field: El) -> El {
    field.on_edit_opt(|s: &mut H| s.pickers_mut().manage_search_mut())
}

fn menu_scrim_impl<H: PickerHost>(key: String, close: MenuCloseFn) -> El {
    pop::scrim_with::<H>(key, |s: &H| s.knobs(), move |s: &mut H, tx: &mut Tx| {
        close(s.pickers_mut(), tx);
    })
}

/// Installs the erased [`PickerHost`] callbacks used by `manage` on `wasm32` (idempotent).
#[inline(never)]
pub fn install_for<H: PickerHost>() {
    if HOST_OPS.get().is_none() {
        HOST_OPS.set(Some(HostOps {
            pickers: pickers_impl::<H>,
            pickers_mut: pickers_mut_impl::<H>,
            knobs: knobs_impl::<H>,
            model_actions: model_actions_impl::<H>,
            run_model_action: run_model_action_impl::<H>,
            wire_search_edit: wire_search_edit_impl::<H>,
            menu_scrim: menu_scrim_impl::<H>,
        }));
    }
}

#[inline]
pub(super) fn note_opened() {}

#[inline]
pub(super) fn cancel_and_wake() {}

#[inline]
pub(super) fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    if s.pickers().manage.is_none() {
        return Vec::new();
    }
    if HOST_OPS.get().is_none() {
        install_for::<S>();
    }
    super::layer_impl(s, p)
}

#[inline]
pub(super) fn pickers(host: &dyn Any) -> Option<&Pickers> {
    HOST_OPS.get().and_then(|ops| (ops.pickers)(host))
}

#[inline]
pub(super) fn with_pickers_mut(host: &mut dyn Any, f: impl FnOnce(&mut Pickers)) {
    if let Some(pk) = HOST_OPS.get().and_then(|ops| (ops.pickers_mut)(host)) {
        f(pk);
    }
}

#[inline]
pub(super) fn with_pickers_mut_or<R>(
    host: &mut dyn Any,
    default: R,
    f: impl FnOnce(&mut Pickers) -> R,
) -> R {
    match HOST_OPS.get().and_then(|ops| (ops.pickers_mut)(host)) {
        Some(pk) => f(pk),
        None => default,
    }
}

#[inline]
pub(super) fn knobs(host: &dyn Any) -> Option<&Knobs> {
    HOST_OPS.get().and_then(|ops| (ops.knobs)(host))
}

#[inline]
pub(super) fn model_actions(host: &dyn Any) -> Vec<ModelAction> {
    match HOST_OPS.get() {
        Some(ops) => (ops.model_actions)(host),
        None => Vec::new(),
    }
}

#[inline]
pub(super) fn run_model_action(host: &mut dyn Any, action: ModelAction, tx: &mut Tx) {
    if let Some(ops) = HOST_OPS.get() {
        (ops.run_model_action)(host, action, tx);
    }
}

#[inline]
pub(super) fn wire_search_edit(field: El) -> El {
    match HOST_OPS.get() {
        Some(ops) => (ops.wire_search_edit)(field),
        None => field,
    }
}

#[inline]
pub(super) fn menu_scrim(key: String, close: MenuCloseFn) -> El {
    match HOST_OPS.get() {
        Some(ops) => (ops.menu_scrim)(key, close),
        None => el().key(key),
    }
}

#[inline]
pub(super) fn cmp_provider_rank(a: &Model, b: &Model) -> Ordering {
    host::cmp_provider_rank(a, b)
}

#[inline]
pub(super) fn newest_first(a: &Model, b: &Model) -> Ordering {
    order::newest_first(a, b)
}

#[inline]
pub(super) fn console_provider_ids(pk: &Pickers) -> HashSet<String> {
    pk.console_provider_ids()
}

#[inline]
pub(super) fn split_free_models<'a>(groups: Vec<(String, Vec<&'a Model>)>) -> FreeSplit<'a> {
    opencode_kit::model::split_free_models(groups)
}

#[inline]
pub(super) fn set_manage_shown(pk: &mut Pickers, keys: Vec<String>, shown: bool) {
    pk.set_manage_shown_direct(keys, shown);
}

#[inline]
pub(super) fn visible(pk: &Pickers, m: &Model) -> bool {
    pk.visible(m)
}

#[inline]
pub(super) fn provider_mark(key: &str) -> Option<&'static Icon> {
    Some(mark::mark(key))
}

#[inline]
pub(super) fn query_new(query: &str) -> Option<search::Query> {
    Some(search::Query::new(query))
}

#[inline]
pub(super) fn query_score(query: &search::Query, fields: &[&str]) -> Option<i64> {
    query.score(fields)
}
