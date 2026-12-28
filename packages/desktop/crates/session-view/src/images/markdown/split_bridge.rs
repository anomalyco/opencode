//! Lazy WebAssembly code-splitting hook table and readiness bridge for [`super::MdStore`],
//! [`crate::images::markdown_pictures`], and [`crate::images::menu`].
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. All `#[doc(hidden)]`
//! entrypoints live on [`DetailsSplitBridge`] with the `md_images_` prefix so concurrent Wave 34
//! splits cannot collide and `session-view/src/lib.rs` stays untouched.

use std::any::{Any, TypeId};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune::{ClipboardContent, Image, PointerPress, Tracked, Tx};

use super::super::budget::{PeerScope, VisibilityMode};
use super::super::{Dragged, FullLoad, MediaStore, markdown_pictures_impl, menu};
use super::{MdMedia, MdStore, Slot};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;
use crate::palette::Pal;

type MdPin<'a> = Option<(Option<&'a str>, &'a str)>;

/// Load state for the lazy Markdown-image hooks in the `attachment_media` Wasm split chunk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MdImagesLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
struct MdImagesHooks {
    host: TypeId,
    table_overhead_bytes: fn(&MdStore) -> usize,
    clear_failed: fn(&MdStore),
    image: fn(&MdStore, Option<&str>, &str) -> Option<Image>,
    full_load: fn(&MdStore, Option<&str>, &str) -> FullLoad,
    natural_size: fn(&MdStore, Option<&str>, &str) -> Option<[u32; 2]>,
    accepts_image: fn(&MdStore, Option<&str>, &str) -> bool,
    read_image: fn(&MdStore, Option<&str>, &str) -> Result<Option<Image>, String>,
    retain_pin: fn(&MdStore, Option<&str>, &str) -> Option<Arc<()>>,
    bytes: fn(&MdStore, Option<&str>, &str) -> Option<Arc<[u8]>>,
    rest: fn(&MdStore),
    rest_hidden: fn(&MdStore, usize, MdPin<'_>),
    resume_visible: fn(&MdStore) -> bool,
    trim_rest: fn(&MdStore, MdPin<'_>),
    trim_tab_switch: fn(&MdStore, MdPin<'_>),
    trim: fn(&MdStore, usize, usize, usize, MdPin<'_>, PeerScope),
    trim_pixels: fn(&MdStore, usize, usize, MdPin<'_>, PeerScope),
    export_bytes: fn(&MdStore) -> (usize, usize),
    drain_and_measure: fn(&MdStore) -> (usize, usize),
    evict_as_peer: fn(&MdStore, usize, usize) -> (usize, usize),
    markdown_pictures: fn(&Pal, rune_kit::Markdown, MdMedia) -> rune_kit::Markdown,
    menu_open_default: fn(&mut dyn Any, menu::MenuAt, PointerPress, &mut Tx),
    menu_run: fn(&mut dyn Any, &Dragged, &str, &mut Tx) -> bool,
    menu_clipboard: fn(&MediaStore, &Dragged) -> Option<ClipboardContent>,
}

thread_local! {
    static HOOKS: Cell<Option<MdImagesHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<MdImagesLoadState> = const { Cell::new(MdImagesLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static VERSION_BUMP: Cell<u64> = const { Cell::new(0) };
}

fn clear_failed_impl(store: &MdStore) {
    store.slots.borrow_mut().retain(|_, slot| !matches!(slot, Slot::Failed(_)));
}

fn menu_open_default_hook<S: TimelineHost>(
    host: &mut dyn Any,
    at: menu::MenuAt,
    press: PointerPress,
    tx: &mut Tx,
) {
    if let Some(s) = host.downcast_mut::<S>() {
        menu::open_default_impl(s, at, press, tx);
    }
}

fn menu_run_hook<S: TimelineHost>(host: &mut dyn Any, d: &Dragged, id: &str, tx: &mut Tx) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| menu::run_impl(s, d, id, tx))
}

fn set_load_state(next: MdImagesLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == MdImagesLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), MdImagesLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(MdImagesLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn defer_load() {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
}

impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn md_images_register_wake(wake: fn()) {
        HOST_WAKE.set(Some(wake));
    }

    #[doc(hidden)]
    pub fn md_images_set_state(next: MdImagesLoadState) {
        set_load_state(next);
    }

    #[doc(hidden)]
    pub fn md_images_load_state() -> MdImagesLoadState {
        LOAD_STATE.get()
    }

    #[doc(hidden)]
    pub fn md_images_is_ready() -> bool {
        HOOKS.get().is_some()
    }

    #[doc(hidden)]
    pub fn md_images_has_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get()
    }

    #[doc(hidden)]
    pub fn md_images_take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    pub fn md_images_request_load_or_retry() {
        match LOAD_STATE.get() {
            MdImagesLoadState::Idle => request_load(),
            MdImagesLoadState::Failed { stale: false } => request_retry(),
            MdImagesLoadState::Loading
            | MdImagesLoadState::Ready
            | MdImagesLoadState::Failed { stale: true } => {}
        }
    }

    #[doc(hidden)]
    pub fn md_images_bump_version() {
        VERSION_BUMP.set(VERSION_BUMP.get().wrapping_add(1));
    }

    #[doc(hidden)]
    pub fn md_images_install<S: TimelineHost>() -> bool {
        HOOKS.set(Some(MdImagesHooks {
            host: TypeId::of::<S>(),
            table_overhead_bytes: MdStore::table_overhead_bytes_impl,
            clear_failed: clear_failed_impl,
            image: MdStore::image_impl,
            full_load: MdStore::full_load_impl,
            natural_size: MdStore::natural_size_impl,
            accepts_image: MdStore::accepts_image_impl,
            read_image: MdStore::read_image_impl,
            retain_pin: MdStore::retain_pin_impl,
            bytes: MdStore::bytes_impl,
            rest: MdStore::rest_impl,
            rest_hidden: MdStore::rest_hidden_impl,
            resume_visible: MdStore::resume_visible_impl,
            trim_rest: MdStore::trim_rest_impl,
            trim_tab_switch: MdStore::trim_tab_switch_impl,
            trim: MdStore::trim_impl,
            trim_pixels: MdStore::trim_pixels_impl,
            export_bytes: MdStore::export_bytes_impl,
            drain_and_measure: MdStore::drain_and_measure_impl,
            evict_as_peer: MdStore::evict_as_peer_impl,
            markdown_pictures: markdown_pictures_impl::<S>,
            menu_open_default: menu_open_default_hook::<S>,
            menu_run: menu_run_hook::<S>,
            menu_clipboard: menu::clipboard_in,
        }));
        DEFERRED_RENDERED.replace(false)
    }
}

#[inline]
pub(super) fn clear_failed(store: &MdStore) {
    if let Some(h) = HOOKS.get() {
        (h.clear_failed)(store);
    }
}

#[inline]
pub(in crate::images) fn markdown_pictures<S: TimelineHost>(
    p: &Pal,
    md: rune_kit::Markdown,
    m: MdMedia,
) -> rune_kit::Markdown {
    if let Some(h) = HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.markdown_pictures)(p, md, m);
    }
    let store = m.store;
    // `rune_kit::Markdown` invokes `.images(...)` only when the document contains an image node,
    // so text-only replies never trigger the `attachment_media` chunk download.
    md.images(move |src| {
        if !store.is_hidden() && !src.trim().is_empty() {
            defer_load();
        }
        None
    })
    .missing_image(rune_kit::markdown::MissingImage::AltText)
}

#[inline]
pub(in crate::images) fn menu_open_default<S: TimelineHost>(
    s: &mut S,
    at: menu::MenuAt,
    press: PointerPress,
    tx: &mut Tx,
) {
    if let Some(h) = HOOKS.get() {
        (h.menu_open_default)(s, at, press, tx);
        return;
    }
    if at.image.is_some() {
        DetailsSplitBridge::md_images_request_load_or_retry();
    }
}

#[inline]
pub(in crate::images) fn menu_run<S: TimelineHost>(
    s: &mut S,
    d: &Dragged,
    id: &str,
    tx: &mut Tx,
) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.menu_run)(s, d, id, tx);
    }
    if matches!(id, menu::COPY | menu::SAVE | menu::OPEN) {
        DetailsSplitBridge::md_images_request_load_or_retry();
        return true;
    }
    false
}

#[inline]
pub(in crate::images) fn menu_clipboard(
    store: &MediaStore,
    d: &Dragged,
) -> Option<ClipboardContent> {
    HOOKS.get().and_then(|h| (h.menu_clipboard)(store, d))
}

impl MdStore {
    /// Changes whenever a picture lands, decodes, or the split chunk finishes installing hooks.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire).wrapping_add(VERSION_BUMP.get())
    }

    #[inline]
    pub(in crate::images) fn table_overhead_bytes(&self) -> usize {
        HOOKS.get().map_or(0, |h| (h.table_overhead_bytes)(self))
    }

    /// The picture for markdown image `src`, deferring chunk download until an image is requested.
    #[inline]
    pub fn image(&self, directory: Option<&str>, src: &str) -> Option<Image> {
        if let Some(h) = HOOKS.get() {
            return (h.image)(self, directory, src);
        }
        if !self.is_hidden() && !src.trim().is_empty() {
            defer_load();
        }
        None
    }

    #[inline]
    pub(crate) fn full_load(&self, directory: Option<&str>, src: &str) -> FullLoad {
        if let Some(h) = HOOKS.get() {
            return (h.full_load)(self, directory, src);
        }
        if self.is_hidden() {
            return FullLoad::Fetching;
        }
        if src.trim().is_empty() || matches!(LOAD_STATE.get(), MdImagesLoadState::Failed { .. }) {
            return FullLoad::Unavailable;
        }
        defer_load();
        FullLoad::Fetching
    }

    #[inline]
    pub(crate) fn natural_size(&self, directory: Option<&str>, src: &str) -> Option<[u32; 2]> {
        HOOKS.get().and_then(|h| (h.natural_size)(self, directory, src))
    }

    #[inline]
    pub(crate) fn accepts_image(&self, d: Option<&str>, s: &str) -> bool {
        if let Some(h) = HOOKS.get() {
            return (h.accepts_image)(self, d, s);
        }
        !s.trim().is_empty() && !matches!(LOAD_STATE.get(), MdImagesLoadState::Failed { .. })
    }

    #[inline]
    pub(crate) fn read_image(&self, directory: Option<&str>, src: &str) -> Result<Option<Image>, String> {
        if let Some(h) = HOOKS.get() {
            return (h.read_image)(self, directory, src);
        }
        if !self.is_hidden() && !src.trim().is_empty() {
            defer_load();
        }
        Ok(None)
    }

    #[inline]
    pub(crate) fn retain_pin(&self, directory: Option<&str>, src: &str) -> Option<Arc<()>> {
        HOOKS.get().and_then(|h| (h.retain_pin)(self, directory, src))
    }

    /// Markdown image `src`'s encoded bytes, once loaded and decoded.
    #[inline]
    pub fn bytes(&self, directory: Option<&str>, src: &str) -> Option<Arc<[u8]>> {
        HOOKS.get().and_then(|h| (h.bytes)(self, directory, src))
    }

    /// Drops all decoded CPU pixels when the split chunk is loaded; no-op while unloaded.
    #[inline]
    pub fn rest(&self) {
        if let Some(h) = HOOKS.get() {
            (h.rest)(self);
        }
    }

    #[inline]
    pub(in crate::images) fn rest_hidden(&self, bytes_budget: usize, pin: MdPin<'_>) {
        if let Some(h) = HOOKS.get() {
            (h.rest_hidden)(self, bytes_budget, pin);
            return;
        }
        self.visibility.set(VisibilityMode::Hidden);
        *self.worker_visibility.lock().unwrap_or_else(|e| e.into_inner()) = VisibilityMode::Hidden;
        self.landed.store(false, Ordering::Release);
    }

    #[inline]
    pub(in crate::images) fn resume_visible(&self) -> bool {
        if let Some(h) = HOOKS.get() {
            return (h.resume_visible)(self);
        }
        if self.visibility.replace(VisibilityMode::Visible) != VisibilityMode::Hidden {
            return false;
        }
        *self.worker_visibility.lock().unwrap_or_else(|e| e.into_inner()) = VisibilityMode::Visible;
        self.version.fetch_add(1, Ordering::AcqRel);
        true
    }

    #[inline]
    pub(in crate::images) fn trim_rest(&self, pin: MdPin<'_>) {
        if let Some(h) = HOOKS.get() {
            (h.trim_rest)(self, pin);
        }
    }

    #[inline]
    pub(in crate::images) fn trim_tab_switch(&self, pin: MdPin<'_>) {
        if let Some(h) = HOOKS.get() {
            (h.trim_tab_switch)(self, pin);
        }
    }

    #[inline]
    pub(in crate::images) fn trim(
        &self,
        pixel_budget: usize,
        bytes_budget: usize,
        global_pixel_budget: usize,
        pin: MdPin<'_>,
        pixel_scope: PeerScope,
    ) {
        if let Some(h) = HOOKS.get() {
            (h.trim)(self, pixel_budget, bytes_budget, global_pixel_budget, pin, pixel_scope);
        }
    }

    #[inline]
    pub(in crate::images) fn trim_pixels(
        &self,
        pixel_budget: usize,
        global_px: usize,
        pin: MdPin<'_>,
        pixel_scope: PeerScope,
    ) {
        if let Some(h) = HOOKS.get() {
            (h.trim_pixels)(self, pixel_budget, global_px, pin, pixel_scope);
        }
    }

    #[inline]
    pub(in crate::images) fn export_bytes(&self) -> (usize, usize) {
        HOOKS.get().map_or((0, 0), |h| (h.export_bytes)(self))
    }

    #[inline]
    pub(in crate::images) fn drain_and_measure(&self) -> (usize, usize) {
        HOOKS.get().map_or((0, 0), |h| (h.drain_and_measure)(self))
    }

    #[inline]
    pub(in crate::images) fn evict_as_peer(&self, px_excess: usize, byte_excess: usize) -> (usize, usize) {
        HOOKS.get().map_or((0, 0), |h| (h.evict_as_peer)(self, px_excess, byte_excess))
    }
}
