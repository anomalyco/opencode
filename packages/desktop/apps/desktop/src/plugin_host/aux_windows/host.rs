//! Lightweight auxiliary Rune window host for plugin-contributed floating windows
//! (`ctx:AddWindow`). Runs in `PluginAuxWindow` mode on `WindowSpec<App>` without adding
//! any field to `struct App` (all per-window state lives in `opencode_kernel::Slot`).

use std::cell::RefCell;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::virtual_key::with_prefixed_key;
#[cfg(not(target_arch = "wasm32"))]
use rune::{AppSpec, Cx, WindowHandle, WindowSpec, col, el};
use rune::{AppHandle, El, Tx};
use rustc_hash::FxHashMap;

#[cfg(not(target_arch = "wasm32"))]
use super::machine::AuxWindowEvent;
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::palette::pal;

/// Per-auxiliary-window host configuration stored in `App::kernel.slots` (zero `App` fields).
#[derive(Default)]
pub struct AuxHostSlot {
    pub config: Option<AuxHostConfig>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AuxHostSlot {
    fn drop(&mut self) {
        if let Some(cfg) = &self.config {
            let mk = cfg.mailbox_key;
            let _ok = PENDING_AUX_SUBMIT.try_with(|m| m.borrow_mut().retain(|_, (k, _)| *k != mk));
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct AuxHostConfig {
    pub mailbox_key: u64,
    pub parent_app: AppHandle<App>,
    pub plugin_id: Rc<str>,
    pub window_id: String,
    pub transparent: bool,
    pub generation: u64,
    pub last_size: (f32, f32),
    #[cfg(not(target_arch = "wasm32"))]
    pub focused_embed_tab: Option<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub live_scale: f32,
    #[cfg(not(target_arch = "wasm32"))]
    pub families: (String, String),
}

/// Kernel state slot present on auxiliary plugin windows.
pub static AUX_HOST: opencode_kernel::Slot<AuxHostSlot> = opencode_kernel::Slot::new();

/// Shadow `TextEdit` kept inside an auxiliary plugin window for 0 ms keystroke echo.
pub struct AuxEditorEntry {
    pub edit: rune::TextEdit,
    pub last_parent_text: String,
    pub seed_ver: u64,
}

/// Per-auxiliary-window shadow editors synced back to the owning parent window's `EditorStore`.
#[derive(Default)]
pub struct AuxEditorsSlot {
    pub editors: FxHashMap<String, FxHashMap<usize, AuxEditorEntry>>,
}

/// Kernel state slot holding shadow editors for editable `ui.field` nodes in auxiliary windows.
pub static AUX_EDITORS: opencode_kernel::Slot<AuxEditorsSlot> = opencode_kernel::Slot::new();

type PendingForwardMap = FxHashMap<u64, Vec<(Rc<str>, crate::plugin_host::cx::Request)>>;
#[cfg(not(target_arch = "wasm32"))]
type PendingAuxSubmit = FxHashMap<u64, (u64, rune_psychoscript::Press)>;

thread_local! {
    /// UI-thread mailbox of freshly rendered `El` subtrees keyed by process-wide unique `mailbox_key`.
    static MAILBOX: RefCell<FxHashMap<u64, El>> = RefCell::new(FxHashMap::default());
    /// Active `(parent_app, optional_aux_waker)` while rendering an auxiliary window's JS `render`.
    static AUX_RENDER_CTX: RefCell<Option<(AppHandle<App>, Option<rune::Waker>)>> = const { RefCell::new(None) };
    /// UI-thread fallback queue for any `cx::Request`s raised outside the native event router.
    static PENDING_FORWARD: RefCell<PendingForwardMap> = RefCell::new(FxHashMap::default());
    #[cfg(not(target_arch = "wasm32"))]
    static PENDING_AUX_SUBMIT: RefCell<PendingAuxSubmit> = RefCell::new(FxHashMap::default());
}

#[cfg(not(target_arch = "wasm32"))]
static NEXT_AUX_SUBMIT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Returns the auxiliary window's shadow `TextEdit` for `(plugin, index)`, seeding from the
/// parent snapshot on first edit or after an external parent `SetText` update.
#[cfg(not(target_arch = "wasm32"))]
pub fn get_or_seed_aux_editor<'a>(
    app: &'a mut App,
    plugin: &str,
    index: usize,
    seed_text: &str,
    seed_anchor: usize,
    seed_focus: usize,
    seed_ver: u64,
) -> &'a mut rune::TextEdit {
    let slot = app.kernel.slots.get_mut(&AUX_EDITORS);
    if !slot.editors.contains_key(plugin) {
        slot.editors.insert(plugin.to_owned(), FxHashMap::default());
    }
    let Some(by_index) = slot.editors.get_mut(plugin) else {
        unreachable!("plugin entry inserted immediately above");
    };
    let entry = by_index.entry(index).or_insert_with(|| {
        let mut edit = rune::TextEdit::new(seed_text);
        let a = edit.text.floor_char_boundary(seed_anchor.min(edit.text.len()));
        let b = edit.text.floor_char_boundary(seed_focus.min(edit.text.len()));
        edit.set_selection(a, b);
        AuxEditorEntry { edit, last_parent_text: seed_text.to_owned(), seed_ver }
    });
    if entry.seed_ver != seed_ver {
        let a_seed = seed_text.floor_char_boundary(seed_anchor.min(seed_text.len()));
        let b_seed = seed_text.floor_char_boundary(seed_focus.min(seed_text.len()));
        if seed_text != entry.last_parent_text && seed_text != entry.edit.text {
            entry.edit.text.clear();
            entry.edit.text.push_str(seed_text);
            entry.edit.set_selection(a_seed, b_seed);
        } else if seed_text == entry.edit.text && (entry.edit.anchor != a_seed || entry.edit.focus != b_seed) {
            entry.edit.set_selection(a_seed, b_seed);
        }
        entry.last_parent_text.clear();
        entry.last_parent_text.push_str(seed_text);
        entry.seed_ver = seed_ver;
    }
    &mut entry.edit
}

/// Forwards the shadow `TextEdit` state back to the owning parent window's `EditorStore`.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_aux_editor_to_parent(aux: &mut App, plugin: &str, index: usize) {
    let Some(parent) = parent_app(aux) else { return };
    let Some(entry) = aux
        .kernel
        .slots
        .get_mut(&AUX_EDITORS)
        .editors
        .get_mut(plugin)
        .and_then(|by_index| by_index.get_mut(&index))
    else {
        return;
    };
    let text = entry.edit.text.clone();
    let anchor = entry.edit.anchor;
    let focus = entry.edit.focus;
    let focused = entry.edit.focused;
    entry.last_parent_text.clone_from(&text);
    let plugin = plugin.to_owned();
    parent.update(move |parent_app: &mut App, tx: &mut Tx| {
        let changed = crate::plugin_host::editors::sync_from_aux(parent_app, &plugin, index, &text, anchor, focus, focused);
        if changed {
            crate::plugin_host::input_changed(parent_app, &plugin, index, tx);
        }
        let _ = super::sync_renders(parent_app, tx);
    });
}

/// Forwards a submit event from an auxiliary window's shadow editor to the owning parent window.
#[cfg(not(target_arch = "wasm32"))]
pub fn submit_aux_editor_to_parent(
    aux: &mut App,
    plugin: &str,
    index: usize,
    on_submit: Option<rune_psychoscript::Press>,
) {
    sync_aux_editor_to_parent(aux, plugin, index);
    let Some(parent) = parent_app(aux) else { return };
    let mailbox_key = aux.kernel.slots.try_untracked(&AUX_HOST).and_then(|s| s.config.as_ref().map(|c| c.mailbox_key)).unwrap_or(0);
    let submit_id = on_submit.map(|cb| {
        let id = NEXT_AUX_SUBMIT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        PENDING_AUX_SUBMIT.with(|m| m.borrow_mut().insert(id, (mailbox_key, cb)));
        id
    });
    let plugin = plugin.to_owned();
    parent.update(move |parent_app: &mut App, tx: &mut Tx| {
        let cb = submit_id.and_then(|id| PENDING_AUX_SUBMIT.with(|m| m.borrow_mut().remove(&id).map(|(_, cb)| cb)));
        crate::plugin_host::ui::nodes::field::fire_submit(parent_app, &plugin, index, cb.as_ref(), tx);
        let _ = super::sync_renders(parent_app, tx);
    });
}

/// Forwards a handed `KeyPressed` chord from an auxiliary window's shadow editor to the parent.
#[cfg(not(target_arch = "wasm32"))]
pub fn key_aux_editor_to_parent(aux: &mut App, plugin: &str, index: usize, name: &str) {
    let Some(parent) = parent_app(aux) else { return };
    let plugin = plugin.to_owned();
    let name = name.to_owned();
    parent.update(move |parent_app: &mut App, tx: &mut Tx| {
        tx.instant();
        crate::plugin_host::key_pressed(parent_app, &plugin, index, &name, tx);
        let _ = super::sync_renders(parent_app, tx);
    });
}

/// Stores a freshly rendered `El` subtree for auxiliary window `mailbox_key`.
pub(super) fn put_mailbox(mailbox_key: u64, tree: El) {
    MAILBOX.with(|m| {
        m.borrow_mut().insert(mailbox_key, tree);
    });
}

/// Takes the pending `El` subtree for `mailbox_key`, if one is waiting.
#[cfg(not(target_arch = "wasm32"))]
fn take_mailbox(mailbox_key: u64) -> Option<El> {
    MAILBOX.with(|m| m.borrow_mut().remove(&mailbox_key))
}

/// Drops any stashed `El` subtree and pending forwarded queues when an auxiliary window closes.
pub(super) fn clear_mailbox(mailbox_key: u64) {
    MAILBOX.with(|m| {
        m.borrow_mut().remove(&mailbox_key);
    });
    PENDING_FORWARD.with(|q| {
        q.borrow_mut().remove(&mailbox_key);
    });
}

/// Runs `f` with `(parent, aux_waker)` marked as the active auxiliary-window render context.
pub(super) fn with_aux_render_context<R>(
    ctx: Option<(AppHandle<App>, Option<rune::Waker>)>,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<(AppHandle<App>, Option<rune::Waker>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            AUX_RENDER_CTX.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let prev = AUX_RENDER_CTX.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), ctx));
    let _guard = Restore(prev);
    f()
}

/// Active `(parent_app, aux_waker)` when the current plugin render is building an auxiliary window.
pub fn aux_render_context() -> Option<(AppHandle<App>, Option<rune::Waker>)> {
    AUX_RENDER_CTX.with(|cell| cell.borrow().clone())
}

/// Whether `app` is a lightweight plugin auxiliary window.
pub fn is_aux(app: &App) -> bool {
    app.kernel.slots.try_untracked(&AUX_HOST).is_some_and(|s| s.config.is_some())
}

/// Owning parent window's `AppHandle<App>` when `app` is a plugin auxiliary window.
pub fn parent_app(app: &App) -> Option<AppHandle<App>> {
    app.kernel
        .slots
        .try_untracked(&AUX_HOST)
        .and_then(|s| s.config.as_ref())
        .map(|c| c.parent_app.clone())
}

/// Current DPI scale of an auxiliary window (live, updated from `Cx::env().scale`).
#[cfg(not(target_arch = "wasm32"))]
pub fn aux_live_scale(app: &App) -> f32 {
    app.kernel
        .slots
        .try_untracked(&AUX_HOST)
        .and_then(|s| s.config.as_ref())
        .map(|c| c.live_scale)
        .filter(|s| *s > 0.0)
        .unwrap_or_else(|| crate::windows::view_scale(app))
}

/// Records which embed tab currently has keyboard/IME focus inside an auxiliary window.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_aux_focused_embed(app: &mut App, tab_id: Option<u64>) {
    let changed = app
        .kernel
        .slots
        .try_untracked(&AUX_HOST)
        .and_then(|s| s.config.as_ref())
        .is_some_and(|c| c.focused_embed_tab != tab_id);
    if changed
        && let Some(cfg) = app.kernel.slots.try_get_mut(&AUX_HOST).and_then(|s| s.config.as_mut())
    {
        cfg.focused_embed_tab = tab_id;
    }
}

/// Safety-net forwarder for any `cx::Request`s raised by callbacks that bypassed the event router.
pub fn forward_requests(app: &mut App) {
    let Some(parent) = parent_app(app) else { return };
    let asked = crate::plugin_host::cx::take_asked(app);
    if asked.is_empty() {
        parent.wake();
        return;
    }
    let key = app
        .kernel
        .slots
        .try_untracked(&AUX_HOST)
        .and_then(|s| s.config.as_ref())
        .map_or(0, |c| c.mailbox_key);
    PENDING_FORWARD.with(|q| q.borrow_mut().entry(key).or_default().extend(asked));
    parent.update(move |parent_app: &mut App, tx: &mut Tx| {
        let items = PENDING_FORWARD.with(|q| q.borrow_mut().remove(&key).unwrap_or_default());
        for (plugin, req) in items {
            crate::plugin_host::cx::ask_in(parent_app, &plugin, req);
        }
        crate::plugin_host::requests::carry_out(parent_app, tx);
        let _ = super::sync_renders(parent_app, tx);
    });
}

/// Stores the auxiliary window's waker so renderer-tier changes can wake [`poll_aux`].
#[cfg(not(target_arch = "wasm32"))]
fn setup_aux(s: &mut App, waker: rune::Waker) {
    *s.waker = Some(waker);
}

/// Minimal `poll` for auxiliary windows: stays idle unless woken by parent updates or a
/// renderer-tier transition that changes GPU-gated text rendering.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_aux(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    *s.clock = now;
    crate::text_rendering::poll(s, tx)
}

/// View function for a lightweight plugin auxiliary window.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn view(s: &App, cx: &mut Cx<App>) -> El {
    crate::text_rendering::note_renderer(s, cx.renderer_kind(), cx.render_tier());
    let _render_tier = opencode_ui::style::enter_render_tier(cx.render_tier());
    let _system_accent = opencode_ui::enter_system_accent(cx.core.system_accent);
    match cx.system_contrast() {
        Some(c) => crate::themes::set_active(crate::themes::contrast(&c)),
        None => crate::themes::set_active(&s.settings.theme),
    }
    cx.reduced_motion(*s.appearance_state.reduced_motion);
    let dark = s.dark(cx);
    let p = pal(dark);
    let env_scale = cx.env().scale;
    let instant = opencode_ui::style::INSTANT;
    let Some(cfg) = s.kernel.slots.try_get(&AUX_HOST).and_then(|slot| slot.config.as_ref()) else {
        return el().w_full().h_full().hover_motion_within(instant, instant);
    };
    let mailbox_key = cfg.mailbox_key;
    let generation = cfg.generation;
    let transparent = cfg.transparent;
    let mut key_buf = [0u8; 20];
    let mut key_at = key_buf.len();
    let mut n = mailbox_key;
    loop {
        key_at -= 1;
        key_buf[key_at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let mailbox_digits = std::str::from_utf8(&key_buf[key_at..]).unwrap_or("0");
    let body = with_prefixed_key("plugin-aux-body-", mailbox_digits, |k| {
        rune::memo::memo_with_hash(k, generation, || {
            if let Some(tree) = take_mailbox(mailbox_key) {
                tree
            } else {
                // Environment change (scale / color scheme) invalidated memo: ask parent to re-render.
                let plugin_miss = cfg.plugin_id.to_string();
                let win_miss = cfg.window_id.clone();
                cfg.parent_app.update(move |parent_app: &mut App, tx: &mut Tx| {
                    super::force_rerender(parent_app, &plugin_miss, &win_miss, mailbox_key, tx);
                });
                el().w_full().h_full()
            }
        })
    });
    let parent_resize = cfg.parent_app.clone();
    let plugin_resize = cfg.plugin_id.to_string();
    let win_resize = cfg.window_id.clone();
    let mut root = with_prefixed_key("plugin-aux-root-", mailbox_digits, |k| col().key(k))
        .w_full()
        .h_full()
        .hover_motion_within(instant, instant)
        .on_layout_tx(move |aux: &mut App, [_, _, w, h], tx| {
            let (scale_changed, size_changed) = aux
                .kernel
                .slots
                .try_untracked(&AUX_HOST)
                .and_then(|slot| slot.config.as_ref())
                .map_or((false, false), |c| {
                    (
                        c.live_scale.to_bits() != env_scale.to_bits(),
                        (c.last_size.0 - w).abs() > 0.5 || (c.last_size.1 - h).abs() > 0.5,
                    )
                });
            if (scale_changed || size_changed)
                && let Some(c) =
                    aux.kernel.slots.try_get_mut(&AUX_HOST).and_then(|slot| slot.config.as_mut())
            {
                if scale_changed {
                    c.live_scale = env_scale;
                }
                if size_changed {
                    c.last_size = (w, h);
                }
            }
            if size_changed {
                let p = plugin_resize.clone();
                let id = win_resize.clone();
                parent_resize.update(move |parent_app: &mut App, tx: &mut Tx| {
                    super::handle_event(
                        parent_app,
                        &p,
                        &id,
                        AuxWindowEvent::Resized { mailbox_key, width: w, height: h },
                        tx,
                    );
                });
            }
            tx.live_only();
        })
        .child(body)
        .children(crate::overlays::target::host_layers());
    if !transparent {
        root = root.fill(p.bg_base);
    }
    root
}

/// Parameters needed to spawn a native auxiliary OS window.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct SpawnParams {
    pub mailbox_key: u64,
    pub parent_app: AppHandle<App>,
    pub plugin_id: String,
    pub window_id: String,
    pub title: String,
    pub width: f32,
    pub height: f32,
    pub min_width: Option<f32>,
    pub min_height: Option<f32>,
    pub resizable: bool,
    pub always_on_top: bool,
    pub frameless: bool,
    pub transparent: bool,
    pub click_through: bool,
    pub position: Option<(f64, f64)>,
    pub theme: String,
    pub scheme: crate::settings::Scheme,
    pub reduced_motion: bool,
    pub text_renderer: crate::text_rendering::TextRenderer,
    pub families: (&'static str, &'static str),
    pub generation: u64,
}

#[cfg(not(target_arch = "wasm32"))]
fn on_aux_focus(s: &mut App, focused: bool, _: &mut Tx) {
    let Some(cfg) = s.kernel.slots.try_untracked(&AUX_HOST).and_then(|slot| slot.config.as_ref()) else {
        return;
    };
    let parent = cfg.parent_app.clone();
    let plugin = cfg.plugin_id.to_string();
    let id = cfg.window_id.clone();
    let mailbox_key = cfg.mailbox_key;
    parent.update(move |p: &mut App, tx: &mut Tx| {
        super::handle_event(p, &plugin, &id, AuxWindowEvent::FocusChanged { mailbox_key, focused }, tx);
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn on_aux_close(s: &mut App, _: &mut Tx) {
    let Some(cfg) = s.kernel.slots.try_untracked(&AUX_HOST).and_then(|slot| slot.config.as_ref()) else {
        return;
    };
    let parent = cfg.parent_app.clone();
    let plugin = cfg.plugin_id.to_string();
    let id = cfg.window_id.clone();
    let mailbox_key = cfg.mailbox_key;
    parent.update(move |p: &mut App, tx: &mut Tx| {
        super::handle_event(p, &plugin, &id, AuxWindowEvent::Closed { mailbox_key }, tx);
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn on_aux_ime(s: &mut App, ime: &rune::Ime, _: &mut Tx) -> bool {
    let Some(cfg) = s.kernel.slots.try_untracked(&AUX_HOST).and_then(|slot| slot.config.as_ref()) else {
        return false;
    };
    let Some(tab_id) = cfg.focused_embed_tab else {
        return false;
    };
    let parent = cfg.parent_app.clone();
    let ime = ime.clone();
    parent.update_if(move |p: &mut App, _| {
        if rune::Tracked::untracked(&p.workspace_panes.browser)
            .host
            .tab_ime_needs_dispatch(tab_id, &ime)
        {
            let _ = p.workspace_panes.browser.host.embed_ime(tab_id, &ime);
        }
        false
    });
    true
}

/// Spawns a lightweight native auxiliary Rune window and returns `(WindowHandle, AppHandle<App>)`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn spawn_os_window(params: SpawnParams) -> (WindowHandle, AppHandle<App>) {
    let SpawnParams {
        mailbox_key,
        parent_app,
        plugin_id,
        window_id,
        title,
        width,
        height,
        min_width,
        min_height,
        resizable,
        always_on_top,
        frameless,
        transparent,
        click_through,
        position,
        theme,
        scheme,
        reduced_motion,
        text_renderer,
        families,
        generation,
    } = params;
    let initial_title: &'static str = if title.is_empty() {
        "OpenCode"
    } else {
        crate::plugin_host::icons::intern(&title)
    };
    let init_parent = parent_app.clone();
    let init_plugin = plugin_id.clone();
    let init_win = window_id.clone();
    let init_theme = theme;
    let init_families = (families.0.to_owned(), families.1.to_owned());
    let initial_smoothing = crate::text_rendering::effective_mode(
        text_renderer,
        crate::text_rendering::HardwareGpu::Pending,
    );
    let app_spec = AppSpec {
        fonts: crate::fonts(),
        families,
        setup: Some(setup_aux),
        poll: Some(poll_aux),
        ..AppSpec::new(initial_title, (width, height), App::default, view)
    };
    let mut rune_app = rune::App::new(app_spec)
        .gpu_backend(rune::GpuBackend::Metal)
        .color_scheme(scheme.color_scheme())
        .font_smoothing(initial_smoothing)
        .cpu_first(crate::appearance::launch_cpu_first())
        .release_gpu_when_minimized(std::time::Duration::from_secs(30))
        .init(move || {
            let mut app = App { kernel: crate::kernel::build(), ..App::default() };
            *app.window = crate::windows::Window::unsaved();
            app.settings.theme = init_theme;
            app.settings.scheme = scheme;
            app.settings.text_renderer = text_renderer;
            *app.appearance_state.reduced_motion = reduced_motion;
            app.kernel.slots.insert(
                &AUX_HOST,
                AuxHostSlot {
                    config: Some(AuxHostConfig {
                        mailbox_key,
                        parent_app: init_parent,
                        plugin_id: init_plugin.into(),
                        window_id: init_win,
                        transparent,
                        generation,
                        last_size: (width, height),
                        focused_embed_tab: None,
                        live_scale: 1.0,
                        families: init_families,
                    }),
                },
            );
            app
        });
    if frameless {
        rune_app = rune_app.chrome(rune::Chrome {
            full_size_content: true,
            traffic_lights: None,
            drag_regions: true,
        });
    }
    let rune_app = rune_app.on_focus(on_aux_focus).on_close(on_aux_close).on_ime(on_aux_ime);
    let app_handle = rune_app.handle();
    let mut spec = WindowSpec::from_app(format!("plugin-aux-{mailbox_key}"), rune_app)
        .ambient_fps(crate::AMBIENT_FPS)
        .reveal_fps(crate::REVEAL_FPS)
        .unfocused_fps(crate::UNFOCUSED_FPS)
        // Cap auxiliary plugin windows to 2 CAMetalLayer drawables on macOS (main windows keep 3
        // for 120 Hz ProMotion smoothness). Ignored on Windows, Linux, and the web.
        .frame_latency(1);
    if let Some(pos) = position {
        spec = spec.logical_position(pos);
    }
    spec.options.borderless = frameless;
    spec.options.transparent = transparent;
    spec.options.click_through = click_through;
    spec.options.always_on_top = always_on_top;
    spec.options.resizable = resizable;
    spec.options.min_size = Some((
        min_width.unwrap_or(0.0).max(0.0),
        min_height.unwrap_or(0.0).max(0.0),
    ));
    let created_parent = parent_app;
    let created_plugin = plugin_id;
    let created_win = window_id;
    spec = spec.on_created(move |native| {
        let p = created_plugin.clone();
        let id = created_win.clone();
        created_parent.update(move |parent: &mut App, tx: &mut Tx| {
            super::on_os_created(parent, &p, &id, mailbox_key, native, tx);
        });
    });
    let handle = rune::open_window(spec);
    (handle, app_handle)
}
