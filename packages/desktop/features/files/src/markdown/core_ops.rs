//! Safe `Copy` function-pointer table registered from the `workspace_code` WebAssembly chunk so
//! the lazy `workspace_markdown` chunk never coerces `H` to `dyn FilesHost` or holds direct call
//! edges into `workspace_code`-owned helpers (`links`, `link_tip`, `frontmatter::view`,
//! `mermaid::preview`, `FilePictures::new`, and `split_bridge::replay_pending`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-files` has no
//! `build.rs` check-cfg for split web builds. Only [`build_core_ops`] and [`install_core_for`]
//! reference the concrete `workspace_code` implementations; every reader loads the
//! zero-initialized thread-local `Cell` and returns a safe no-op, `None`, or empty fallback
//! without panicking if invoked before registration.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{El, Tx, el};
use rune_kit::MarkdownStyle;

use super::{FilePictures, PropertiesShown, split_bridge};
use crate::FilesHost;
use crate::frontmatter::Property;

type AsHostFn = fn(&dyn Any) -> Option<&dyn FilesHost>;
type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn FilesHost>;
type ReplayPendingFn = fn(&mut dyn Any, &mut Tx);
type OpenLinkFn = fn(&mut dyn Any, &str, &str, &str, &mut Tx);
type LinkTipVersionFn = fn() -> u64;
type LinkTipFn = fn(&str, &str) -> Option<String>;
type FrontmatterViewFn = fn(&Pal, &str, &str, &[Property], PropertiesShown) -> El;
type MermaidPreviewFn = fn(&Pal, El, u64, Option<u64>, Rc<str>, Rc<MarkdownStyle>) -> El;
type FilePicturesFn = fn(&dyn FilesHost, &str) -> Option<FilePictures>;

/// `Copy` table of `workspace_code`-owned helpers invoked indirectly by `workspace_markdown`.
#[derive(Clone, Copy)]
pub struct MarkdownCoreOps {
    as_host: AsHostFn,
    as_host_mut: AsHostMutFn,
    replay_pending: ReplayPendingFn,
    open_link: OpenLinkFn,
    link_tip_version: LinkTipVersionFn,
    link_tip: LinkTipFn,
    frontmatter_view: FrontmatterViewFn,
    mermaid_preview: MermaidPreviewFn,
    file_pictures: FilePicturesFn,
}

thread_local! {
    static CORE_OPS: Cell<Option<MarkdownCoreOps>> = const { Cell::new(None) };
}

/// Builds the `workspace_code`-owned helper table for host `H`.
///
/// Called exclusively from `workspace_code`'s secondary entry on split `wasm32` builds and from
/// [`install_core_for`] before Frame 0 on unsplit `wasm32` builds.
#[inline(never)]
pub fn build_core_ops<H: FilesHost + 'static>() -> MarkdownCoreOps {
    MarkdownCoreOps {
        as_host: as_host_impl::<H>,
        as_host_mut: as_host_mut_impl::<H>,
        replay_pending: replay_pending_impl::<H>,
        open_link: open_link_impl::<H>,
        link_tip_version: crate::link_tip::version,
        link_tip: crate::link_tip::tip,
        frontmatter_view: crate::frontmatter::view::<H>,
        mermaid_preview: crate::mermaid::preview::<H>,
        file_pictures: FilePictures::new,
    }
}

/// Registers a [`MarkdownCoreOps`] table (idempotent) for the current UI thread.
#[inline(never)]
pub fn install_core_ops(ops: MarkdownCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Builds and registers the [`MarkdownCoreOps`] table (idempotent) for host `H`.
///
/// Must run synchronously before Frame 0 on unsplit `wasm32` builds, ahead of
/// [`split_bridge::install_for`].
#[inline(never)]
pub fn install_core_for<H: FilesHost + 'static>() {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(build_core_ops::<H>()));
    }
}

/// Returns `true` once [`MarkdownCoreOps`] has been registered on this thread.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

/// Replays any buffered heading navigation target for `host` through the registered
/// `workspace_code` table, discarding it without panicking if core ops are unavailable.
pub fn replay_pending_host(host: &mut dyn Any, tx: &mut Tx) {
    let Some(core) = CORE_OPS.get() else {
        split_bridge::clear_pending();
        return;
    };
    (core.replay_pending)(host, tx);
}

#[inline]
pub(super) fn as_host(host: &dyn Any) -> Option<&dyn FilesHost> {
    CORE_OPS.get().and_then(|core| (core.as_host)(host))
}

#[inline]
pub(super) fn as_host_mut(host: &mut dyn Any) -> Option<&mut dyn FilesHost> {
    CORE_OPS.get().and_then(|core| (core.as_host_mut)(host))
}

#[inline]
pub(super) fn open_link(host: &mut dyn Any, sid: &str, path: &str, url: &str, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() {
        (core.open_link)(host, sid, path, url, tx);
    }
}

#[inline]
pub(super) fn link_tip_version() -> u64 {
    CORE_OPS.get().map_or(0, |core| (core.link_tip_version)())
}

#[inline]
pub(super) fn link_tip(url: &str, base: &str) -> Option<String> {
    CORE_OPS.get().and_then(|core| (core.link_tip)(url, base))
}

#[inline]
pub(super) fn frontmatter_view(
    p: &Pal,
    sid: &str,
    path: &str,
    list: &[Property],
    shown: PropertiesShown,
) -> El {
    CORE_OPS
        .get()
        .map_or_else(el, |core| (core.frontmatter_view)(p, sid, path, list, shown))
}

#[inline]
pub(super) fn mermaid_preview(
    p: &Pal,
    card: El,
    id: u64,
    shown: Option<u64>,
    source: Rc<str>,
    style: Rc<MarkdownStyle>,
) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.mermaid_preview)(p, card, id, shown, source, style),
        None => card,
    }
}

#[inline]
pub(super) fn file_pictures(host: &dyn FilesHost, sid: &str) -> Option<FilePictures> {
    CORE_OPS.get().and_then(|core| (core.file_pictures)(host, sid))
}

fn as_host_impl<H: FilesHost + 'static>(host: &dyn Any) -> Option<&dyn FilesHost> {
    host.downcast_ref::<H>().map(|s| s as &dyn FilesHost)
}

fn as_host_mut_impl<H: FilesHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn FilesHost> {
    host.downcast_mut::<H>().map(|s| s as &mut dyn FilesHost)
}

fn replay_pending_impl<H: FilesHost + 'static>(host: &mut dyn Any, tx: &mut Tx) {
    if let Some(s) = host.downcast_mut::<H>() {
        split_bridge::replay_pending(s, tx);
    } else {
        split_bridge::clear_pending();
    }
}

fn open_link_impl<H: FilesHost + 'static>(
    host: &mut dyn Any,
    sid: &str,
    path: &str,
    url: &str,
    tx: &mut Tx,
) {
    if let Some(s) = host.downcast_mut::<H>() {
        crate::links::open_link(s, sid, Some(path), url, tx);
    }
}
