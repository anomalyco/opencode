//! Desktop host adapter for `opencode-feature-open-in` (`features/open-in`).
//!
//! Opening files or folders in local editors/terminals is native-only (`can_open` is always
//! `false` on `wasm32`); on `wasm32` the feature crate is omitted while `open_external`,
//! Copy path (`context` and `pick`), and `App::open_in_path` remain active.

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_open_in::*;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Feature, KernelBuilder, Slot};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Align, el, icon, row};
use rune::{El, PointerPress, Tx};
#[cfg(not(target_arch = "wasm32"))]
use rune_kit::Loader;
use rune_theme_opencode::icons as ic;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::Value;

use crate::App;
use crate::palette::Pal;
#[cfg(not(target_arch = "wasm32"))]
use crate::palette::kit;
#[cfg(not(target_arch = "wasm32"))]
use crate::popup::MenuButton as _;
use crate::popup::{self, Item, Menu};

#[cfg(target_arch = "wasm32")]
pub const FINDER: &str = "finder";

#[cfg(target_arch = "wasm32")]
pub fn open_external(tx: &mut Tx, url: &str) -> bool {
    let trimmed = url.trim();
    if !browser_policy::is_safe_os_external_url(trimmed) {
        return false;
    }
    harness_log::open_url(tx, trimmed)
}

#[cfg(target_arch = "wasm32")]
pub fn finder_label(_: &App) -> &'static str {
    ""
}

#[cfg(target_arch = "wasm32")]
pub fn drag_item(_: &App, _: &str) -> Option<rune::DragItem> {
    None
}

#[cfg(target_arch = "wasm32")]
pub fn pick(s: &mut App, rel: &str, id: &str, _: bool, tx: &mut Tx) {
    if id != "copy" {
        return;
    }
    let Some(p) = s
        .active_session_id()
        .and_then(|sid| s.session_untracked(sid))
        .map(|info| opencode_kit::path::join(info.directory.as_str(), rel))
        .filter(|p| !p.is_empty())
    else {
        return;
    };
    tx.copy(p.clone());
    crate::status_toast::succeed(s, opencode_i18n::t!("common.copied"), p);
}

#[cfg(target_arch = "wasm32")]
pub fn open_current(_: &mut App, _: &str, _: bool, _: bool) {}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static OPEN_IN: Slot<OpenIn> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
impl OpenInHost for App {
    fn open_in(&self) -> &OpenIn {
        self.kernel.slots.get(&OPEN_IN)
    }

    fn open_in_mut(&mut self) -> &mut OpenIn {
        self.kernel.slots.get_mut(&OPEN_IN)
    }

    fn is_local_server(&self) -> bool {
        match &*self.source {
            crate::Source::Live { server, .. } => server.is_local(),
            crate::Source::Fixture => true,
        }
    }

    fn active_session_directory(&self) -> Option<&str> {
        Some(self.session(self.active_session_id()?)?.directory.as_str())
    }

    fn active_session_physical_directory(&self) -> Option<String> {
        let dir = self.active_session_directory()?;
        if !self.can_reveal_outside() || dir.is_empty() {
            return None;
        }
        // Broad-root confinement (`$HOME`, `Desktop`, `Documents`, `Downloads`) protects browser
        // HTML previews (`pinned_local_root`), not explicit user-initiated "Open in <app>" clicks;
        // still pin the verified physical destination once per process so a retargeted local
        // symlink/junction can never redirect later clicks.
        let home = (!self.home.is_empty()).then_some(self.home.as_str());
        opencode_feature_open_in::pinned_open_in_root(dir, home)
    }

    fn read_json(&self, ns: &str, key: &str) -> Option<Value> {
        crate::storage::json(ns, key)
    }

    fn write_json(&self, ns: &str, key: &str, val: &Value) {
        crate::storage::set_json(ns, key, val);
    }
}

/// Renders the native platform icon (or clean monochrome fallback on Linux) for app mark `id` at
/// 16 pt when no vector SVG mark exists in `rune_theme_opencode::app_icons` (for example macOS
/// Finder, Terminal, TextMate, Warp, Xcode, or Linux File Manager and Terminal).
pub(crate) fn native_icon_el(s: &App, p: &Pal, id: &str) -> Option<El> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let scale = opencode_ui::scroller::device_scale();
        if let Some(img) = s.kernel.slots.get(&OPEN_IN).native_icon(id, scale) {
            return Some(el().size(16.0, 16.0).pixels_fit(img.pixels(), rune::SurfaceFit::Fit).a11y_hidden());
        }
        let fallback = match id {
            FINDER => Some(&ic::FOLDER),
            "terminal" => Some(&ic::TERMINAL),
            _ => None,
        }?;
        Some(icon(fallback, 16.0).color(p.icon))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, p, id);
        None
    }
}

/// Current selected Open-in app (`(label, icon, busy)`), or `None` on `wasm32`.
pub(crate) fn current_info(s: &App) -> Option<(&'static str, &'static str, bool)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let open_in = s.kernel.slots.get(&OPEN_IN);
        Some((open_in.current_label(), icon_of(open_in.current()), open_in.busy()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        None
    }
}

/// Current Open-in app `(id, label)` when local opening is available and a non-file-manager app is
/// selected (for the header location card's folder submenu).
pub(crate) fn current_non_finder(s: &App) -> Option<(String, &'static str)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !s.can_open_in() {
            return None;
        }
        let open_in = s.kernel.slots.get(&OPEN_IN);
        let id = open_in.current();
        (id != FINDER).then(|| (id.to_owned(), open_in.current_label()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        None
    }
}

/// Installed `(id, label)` apps exposed to plugins (`Workspace:OpenInApps`).
pub(crate) fn apps_for_plugin(s: &App) -> Vec<(&'static str, &'static str)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if s.can_open_in() { s.kernel.slots.get(&OPEN_IN).options() } else { Vec::new() }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        Vec::new()
    }
}

/// Reveals an absolute local fixed-drive `abs_path` in the system file manager (selecting the
/// item; never executes or opens with the default app; no-op on `wasm32`).
pub(crate) fn reveal_abs(s: &mut App, abs_path: String) {
    #[cfg(not(target_arch = "wasm32"))]
    s.kernel.slots.get_mut(&OPEN_IN).reveal_local(abs_path);
    #[cfg(target_arch = "wasm32")]
    let _ = (s, abs_path);
}

impl App {
    /// Opening only works where the server shares this machine's files.
    pub fn can_open_in(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            can_open(self)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Revealing a local file in the OS file manager works on every native desktop OS (Windows, macOS, Linux).
    pub fn can_reveal_outside(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            can_reveal(self)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Returns the already-cached local workspace root pin status without touching disk or
    /// network, or `None` if `raw_dir` has not been pinned yet in this process.
    pub fn cached_pinned_local_root_status(&self, raw_dir: &str) -> Option<browser_policy::LocalWorkspaceRoot> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.can_reveal_outside() || raw_dir.is_empty() {
                return Some(browser_policy::LocalWorkspaceRoot::Unsafe);
            }
            opencode_feature_open_in::cached_pinned_local_root_status(raw_dir)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = raw_dir;
            Some(browser_policy::LocalWorkspaceRoot::Unsafe)
        }
    }

    /// Resolves and pins a known-local workspace root directory once per process (shared across
    /// all windows; returning the verified physical path, never the raw symlink/junction alias).
    /// Returns `None` on remote servers, `wasm32`, refused paths, or past the fail-closed cap.
    pub fn pinned_local_root(&self, raw_dir: &str) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.can_reveal_outside() || raw_dir.is_empty() {
                return None;
            }
            self.pinned_sidecar_root(raw_dir)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = raw_dir;
            None
        }
    }

    /// Process-wide local root pin for callers that already verified the target session belongs
    /// to this machine's sidecar (e.g. `browser_file_roots` for a parked sidecar tab while a
    /// remote server is checked out).
    pub fn pinned_sidecar_root_status(&self, raw_dir: &str) -> browser_policy::LocalWorkspaceRoot {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if raw_dir.is_empty() {
                return browser_policy::LocalWorkspaceRoot::Unsafe;
            }
            let home = (!self.home.is_empty()).then_some(self.home.as_str());
            opencode_feature_open_in::pinned_local_root_status(raw_dir, home)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = raw_dir;
            browser_policy::LocalWorkspaceRoot::Unsafe
        }
    }

    pub fn pinned_sidecar_root(&self, raw_dir: &str) -> Option<String> {
        match self.pinned_sidecar_root_status(raw_dir) {
            browser_policy::LocalWorkspaceRoot::Safe(path) => Some(path),
            _ => None,
        }
    }

    /// Why session `sid`'s folder is refused for browser previews as too broad (`$HOME` or a
    /// filesystem/system/broad-home root), if any.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    pub(crate) fn broad_workspace_refusal(&self, sid: Option<&str>) -> Option<browser_policy::Refusal> {
        self.broad_workspace_refusal_for(None, sid, None)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn broad_workspace_refusal_for(
        &self,
        owner: Option<&opencode_kit::servers::ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
    ) -> Option<browser_policy::Refusal> {
        let dir = self.browser_session_directory_for(owner, sid?, fallback_dir);
        if dir.is_empty() {
            return None;
        }
        use browser_policy::{LocalWorkspaceRoot, Refusal, WorkspaceRootSafety};
        if self.session_server_is_local_for(owner, sid) {
            match self.pinned_sidecar_root_status(&dir) {
                LocalWorkspaceRoot::Home => Some(Refusal::HomeWorkspace),
                LocalWorkspaceRoot::Broad => Some(Refusal::BroadWorkspace),
                _ => None,
            }
        } else {
            match browser_policy::classify_workspace_root(&dir, None) {
                WorkspaceRootSafety::Home => Some(Refusal::HomeWorkspace),
                WorkspaceRootSafety::Broad => Some(Refusal::BroadWorkspace),
                _ => None,
            }
        }
    }

    /// Returns the broad-workspace refusal when decoded local `target` lies inside session `sid`'s
    /// broad folder (used only to pick accurate refusal copy; never grants file access).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn broad_workspace_refusal_for_path(
        &self,
        owner: Option<&opencode_kit::servers::ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        target: &str,
    ) -> Option<browser_policy::Refusal> {
        let broad = self.broad_workspace_refusal_for(owner, sid, fallback_dir)?;
        let dir = self.browser_session_directory_for(owner, sid?, fallback_dir);
        if browser_policy::path_within_root_lex(target, &dir) {
            return Some(broad);
        }
        if matches!(broad, browser_policy::Refusal::HomeWorkspace)
            && let Some(h) = self.home_dir_opt()
            && (browser_policy::path_within_root_lex(target, h)
                || browser_policy::resolve_local_home(h)
                    .is_some_and(|ch| browser_policy::path_within_root_lex(target, &ch)))
        {
            return Some(broad);
        }
        None
    }

    /// The app last picked (Desktop's `plugin.file` `openInApp`).
    pub fn load_open_in(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        load(self);
    }

    /// `rel` in the open session's directory.
    pub fn open_in_path(&self, rel: &str) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            resolve_path(self, rel)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let dir = self.session(self.active_session_id()?)?.directory.as_str();
            Some(if dir.is_empty() {
                rel.to_owned()
            } else if rel.is_empty() {
                dir.to_owned()
            } else {
                [dir.trim_end_matches(['/', '\\']), "/", rel].concat()
            })
        }
    }

    /// Opens `rel` in `app` (the file manager reveals it) and remembers the choice.
    pub fn open_in_app(&mut self, app: &str, rel: &str, remember: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        open_app(self, app, rel, remember);
        #[cfg(target_arch = "wasm32")]
        let _ = (app, rel, remember);
    }

    /// [`App::open_in_app`]; with `reveal` false the file manager opens a folder `rel` rather than
    /// show it selected in its parent, as the toolbar's button and menu do.
    pub fn open_in_app_as(&mut self, app: &str, rel: &str, remember: bool, reveal: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        open_app_as(self, app, rel, remember, reveal);
        #[cfg(target_arch = "wasm32")]
        let _ = (app, rel, remember, reveal);
    }

    /// `Workspace:OpenIn`: opens `path` (absolute, or inside the open session's folder) in `app`,
    /// where the server the window works against shares this machine's files; a file shows
    /// selected in the file manager.
    pub fn open_in_at(&mut self, app: &str, path: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        open_at(self, app, path);
        #[cfg(target_arch = "wasm32")]
        let _ = (app, path);
    }
}

/// Desktop's `OpenInAppMenuItemsV2`: "Open in" over each app with its mark (the current one
/// checked, from the toolbar), then Copy path. When local opening is unavailable (remote servers
/// or `wasm32`), only Copy path is shown so no local app scan or empty group appears.
fn menu(s: &App, with_current: bool) -> Menu {
    let copy = Item::new("copy", opencode_i18n::t!("plugin.file.open.copyPath")).weak_icon(&ic::COPY);
    // menu-v2 content is at least 160 pt wide (`menu.css`).
    #[cfg(not(target_arch = "wasm32"))]
    if s.can_open_in() {
        let apps = menu_options(s, with_current)
            .into_iter()
            .map(|opt| Item::new(opt.item_id, opt.label).app_icon(opt.icon).checked(opt.checked));
        return Menu::new(opencode_i18n::t!("plugin.file.open.in"))
            .min_width(160.0)
            .group(opencode_i18n::t!("plugin.file.open.in"))
            .items(apps)
            .separator()
            .item(copy);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (s, with_current);
    Menu::new(opencode_i18n::t!("plugin.file.view.actions"))
        .min_width(160.0)
        .item(copy)
}

/// Right-click on a tree row: the apps (the file manager revealing the row) when opening locally
/// is available, and Copy path. A file of this computer's drags out of the row too, to Explorer, a
/// browser or a chat app, or back into the composer (`rune::DragItem::within_app`).
pub fn context(row: El, rel: String) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    let row = {
        let dragged = rel.clone();
        row.drag_out(move |s: &App| drag_item(s, &dragged))
    };
    row.on_secondary_press(move |s: &mut App, press: PointerPress, tx: &mut Tx| {
        let rel = rel.clone();
        tx.instant();
        popup::open(s, menu(s, false), press, tx, move |s: &mut App, picked, tx| {
            tx.instant();
            if let Some(id) = picked {
                pick(s, &rel, id, true, tx);
            }
        });
    })
}

/// The toolbar's split button for `rel` (`split-button-v2`): 28 pt tall with 6 pt corners and a
/// 1 pt `border-muted` ring; the remembered app's 16 pt mark opens it, the chevron lists the rest.
/// While a launch runs both halves fade to half and the mark turns to the loader. Nothing where
/// opening isn't possible.
#[cfg(not(target_arch = "wasm32"))]
pub fn button(s: &App, p: &Pal, key: &'static str, rel: &str) -> Option<El> {
    // A multi-root review path carries its root (`@<root>/rel`); only the open session's main
    // root resolves to a workspace file here (a reference root has no Files namespace yet).
    let rel = {
        let main = s
            .active_session_id()
            .and_then(|id| s.session(id))
            .map(|info| opencode_kit::references::main_display(&info.directory));
        match opencode_kit::references::parse_reference_path(rel) {
            Some((root, rest)) if main.as_deref() == Some(root) => rest.to_owned(),
            Some(_) => return None,
            None => rel.to_owned(),
        }
    };
    let rel = rel.as_str();
    // No app is handed a file outside the session's folder (#294, #855), here as on the
    // file's own toolbar (`features/files/src/viewer/toolbar.rs` `open_in_button`). Official
    // offers Open in for such a file, but not for a skill's virtual file, which is on no disk
    // (`packages/gui-plugins/src/file/open-in-app.tsx:101-107`): the first is ours' difference
    // since #294, not a new one.
    if !s.can_open_in() || crate::files::data::is_outside(rel) {
        return None;
    }
    let label = s.kernel.slots.get(&OPEN_IN).current_label();
    let (rel_main, rel_menu) = (rel.to_owned(), rel.to_owned());
    let busy = s.kernel.slots.get(&OPEN_IN).busy();
    let chevron_key = format!("{key}-menu");
    let anchor = chevron_key.clone();
    let icon_id = icon_of(s.kernel.slots.get(&OPEN_IN).current());
    let mark = match rune_theme_opencode::app_icons::named(icon_id, p.dark) {
        _ if busy => Loader::new().size(14.0).build(&kit(p)),
        Some(glyph) => icon(glyph, 16.0),
        None => native_icon_el(s, p, icon_id).unwrap_or_else(|| el().size(16.0, 16.0)),
    };
    let main = el()
        .key(format!("{key}-run"))
        .size(28.0, 28.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .role("button")
        .label(opencode_i18n::t!("plugin.file.open.ariaLabel", app = label))
        .help(opencode_i18n::t!("plugin.file.open.ariaLabel", app = label))
        .layer_opacity(if busy { 0.5 } else { 1.0 })
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            open_current(s, &rel_main, false, false);
        })
        .child(mark);
    let main = opencode_ui::focus::split_half(main, p, 6.0, false);
    let open = s.popup.open_at(&chevron_key);
    let menu_anchor = chevron_key.clone();
    let chev = el()
        .key(chevron_key)
        .size(20.0, 28.0)
        .center()
        .fill(if open { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(if open { rune::Color::TRANSPARENT } else { p.hover })
        .press(if open { rune::Color::TRANSPARENT } else { p.pressed })
        .role("button")
        .label_static(opencode_i18n::t!("plugin.file.open.menu"))
        .expanded(open)
        .layer_opacity(if busy { 0.5 } else { 1.0 })
        .menu_button(menu_anchor, move |s: &mut App, tx: &mut Tx| {
            if s.kernel.slots.get(&OPEN_IN).busy() {
                return;
            }
            let rel = rel_menu.clone();
            tx.instant();
            popup::open(s, menu(s, true).align(Align::End), anchor.clone(), tx, move |s: &mut App, picked, tx| {
                tx.instant();
                if let Some(id) = picked {
                    pick(s, &rel, id, false, tx);
                }
            });
        })
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon));
    let chev = if open { chev } else { chev.help(opencode_i18n::t!("plugin.file.open.menu")) };
    let chev = opencode_ui::focus::split_half(chev, p, 6.0, true);
    // Outer corners are rounded directly on `main` ([6, 0, 0, 6]) and `chev` ([0, 6, 6, 0]) via
    // `split_half` (mirrored automatically by Rune in RTL), avoiding a container `clip_rounded` layer.
    Some(
        row()
            .key(key)
            .h(28.0)
            .radius(6.0)
            .box_shadow(rune::Shadow { spread: 1.0, color: p.border_muted, inset: true, ..rune::Shadow::default() })
            .center_y()
            .child(main)
            .child(chev),
    )
}

/// Kernel feature registration for Open in app detection and launch polling.
#[cfg(not(target_arch = "wasm32"))]
pub struct OpenInFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for OpenInFeature {
    fn id(&self) -> &'static str {
        "feature.open_in"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&OPEN_IN);
        builder.add_setup("open_in.waker", |s, w| {
            let live = matches!(&*s.source, crate::Source::Live { .. });
            let open_in = s.kernel.slots.get_mut(&OPEN_IN);
            open_in.set_waker(w);
            if live && !crate::headless() {
                open_in.detect();
            }
        });
        // Precaution: shares `App::toast` with `inbox.sends`.
        builder
            .schedule(crate::tick::stage::INGEST_PAGES, "open_in.poll", |s, _, _| poll(s))
            .after("inbox.sends");
    }
}
