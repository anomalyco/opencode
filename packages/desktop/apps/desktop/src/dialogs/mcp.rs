//! Desktop host adapter for `opencode-feature-mcp` (`features/mcp`).

#[cfg(feature = "perf-monitor")]
pub use opencode_feature_mcp::Detail;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub use opencode_feature_mcp::view;
pub use opencode_feature_mcp::{OVERLAY_ID, SIGN_IN_OVERLAY_ID, SIGN_OUT_OVERLAY_ID};

use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_mcp::sign_in;
use opencode_feature_mcp::{Mcp, McpHost, McpJob, McpRequest};

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::integration::McpServer;
use opencode_kit::servers::ServerKey;
use rune::machine::Attempt;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::keymap::Bind;
use crate::pickers::PickerHost as _;

pub(crate) static MCP: Slot<Mcp> = Slot::new();

/// Split `wasm32` row-trailing shim for `settings.wasm`: reads `MCP` and `ConnectHost::catalogs`
/// directly and routes clicks into `connect_aux` via `aux_loader` without referencing `McpHost`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub mod view {
    use opencode_feature_mcp::view::{TrailingActions, TrailingArgs, trailing_with};
    use opencode_kit::integration::{McpServer, McpStatus};
    use opencode_kit::servers::ServerKey;
    use rune::{El, Tx};
    use session_view::palette::Pal;

    use super::{MCP, active_mcp_server};
    use crate::App;
    use crate::connect::ConnectHost;
    use crate::connect::split::aux_loader::{McpRowAction, run_mcp_row_action};

    /// The switch or Sign in a server row ends with, and View error before it when it failed.
    pub fn trailing(s: &App, p: &Pal, dir: &str, m: &McpServer) -> El {
        let server = active_mcp_server(s);
        let busy = s.kernel.slots.get(&MCP).is_busy_on(&server, dir, &m.name);
        let pending = busy || m.status == McpStatus::Pending;
        let has_credentials = !pending
            && m.integration
                .as_deref()
                .and_then(|id| ConnectHost::catalogs(s).integration_of(&server, Some(dir), id))
                .is_some_and(|integration| integration.connections.iter().any(|c| c.credential));
        trailing_with(
            s,
            p,
            TrailingArgs { server: &server, dir, mcp: m, busy, has_credentials },
            TrailingActions { on_view_error: view_error, on_toggle: toggle, on_sign_out: sign_out },
        )
    }

    fn view_error(s: &mut App, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
        run_mcp_row_action(s, server, dir, name, McpRowAction::ViewError, tx);
    }

    fn toggle(s: &mut App, server: &ServerKey, dir: &str, name: &str, enabled: bool, tx: &mut Tx) {
        run_mcp_row_action(s, server, dir, name, McpRowAction::Toggle { enabled }, tx);
    }

    fn sign_out(s: &mut App, server: &ServerKey, dir: &str, name: &str, tx: &mut Tx) {
        run_mcp_row_action(s, server, dir, name, McpRowAction::SignOut, tx);
    }
}

impl McpHost for App {
    fn mcp(&self) -> &Mcp {
        self.kernel.slots.get(&MCP)
    }

    fn mcp_mut(&mut self) -> &mut Mcp {
        self.kernel.slots.get_mut(&MCP)
    }

    fn mcp_untracked(&self) -> Option<&Mcp> {
        self.kernel.slots.try_untracked(&MCP)
    }

    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        crate::servers::runtime::same_peer_key(a, b)
    }

    fn active_server(&self) -> ServerKey {
        active_mcp_server(self)
    }

    fn foreground_server(&self) -> ServerKey {
        if self.live() {
            crate::servers::runtime::desired(self)
        } else {
            crate::servers::runtime::active(self).clone()
        }
    }

    fn active_directory(&self) -> String {
        active_mcp_directory(self)
    }

    fn integration_on(&self, server: &ServerKey, dir: &str, id: &str) -> Option<opencode_kit::integration::Integration> {
        crate::connect::ConnectHost::catalogs(self).integration_of(server, Some(dir), id).cloned()
    }

    fn can_write(&self) -> bool {
        App::can_write(self)
    }

    fn is_toggle_bind(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        is_mcp_toggle_bind(ev, tx)
    }

    fn can_toggle_shortcut(&self) -> bool {
        can_toggle_mcp_shortcut(self)
    }

    fn before_dialog_open(&mut self) {
        before_mcp_dialog_open(self);
    }

    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        auto_focus_after_mcp(self, tx);
    }

    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        crate::open_in::open_external(tx, url);
    }

    fn spawn_job(&mut self, job: McpJob) {
        let server = crate::servers::runtime::active(self).clone();
        self.spawn_job_on(&server, job);
    }

    fn spawn_job_on(&mut self, server: &ServerKey, job: McpJob) {
        crate::connect::split::spawn_mcp_job_on(self, server, job);
    }

    fn on_toggle_settled(&mut self, dir: &str, attempt: Attempt, ok: bool, tx: &mut Tx) {
        self.start_mcp_settled(dir, attempt, ok, tx);
    }

    fn on_toggle_settled_on(&mut self, server: &ServerKey, dir: &str, attempt: Attempt, ok: bool, tx: &mut Tx) {
        crate::servers::runtime::with_server(self, server, |s| {
            s.start_mcp_settled(dir, attempt, ok, tx);
        });
    }
}

/// The server MCP operations currently work against, without referencing `McpHost`.
pub(crate) fn active_mcp_server(s: &App) -> ServerKey {
    crate::servers::runtime::active(s).clone()
}

/// Whether `ev` matches the configured MCP toggle shortcut, without referencing `McpHost`.
pub(crate) fn is_mcp_toggle_bind(ev: &KeyEvent, tx: &Tx) -> bool {
    Bind::McpToggle.matches_tx(ev, tx)
}

/// Whether the MCP toggle shortcut may fire right now, without referencing `McpHost`.
pub(crate) fn can_toggle_mcp_shortcut(s: &App) -> bool {
    !s.kernel.slots.get(&crate::connect::CONNECT).is_modal_open()
        && !crate::connect::is_loading_connect_modal(s)
}

/// Prepares the shell before opening the MCPs dialog, without referencing `McpHost`.
pub(crate) fn before_mcp_dialog_open(s: &mut App) {
    s.close_picker(false);
    s.composer.focused = false;
}

/// Restores composer focus after closing the MCP or sign-in dialog, without referencing `McpHost`.
pub(crate) fn auto_focus_after_mcp(s: &mut App, tx: &mut Tx) {
    let closed = { let mcp = s.kernel.slots.get(&MCP); mcp.open.is_none() && mcp.sign_in.is_none() && mcp.sign_out.is_none() };
    if closed && s.has_composer() && !s.settings_open() {
        crate::settings::focus_session_heading_or_composer(s, false, tx);
    } else if crate::auto_focus_composer(tx) {
        s.composer.focused = false;
    }
}

/// Folder opened when toggling the MCPs dialog, without referencing `McpHost`.
pub(crate) fn active_mcp_directory(s: &App) -> String {
    let active = crate::servers::runtime::active(s);
    let on_active = |server: &ServerKey| !s.live() || crate::servers::runtime::same_peer_key(server, active);
    match &*s.route {
        crate::Route::Session { server, id } if on_active(server) => {
            let _ = &*s.sessions;
            s.route_session_dir(server, id).unwrap_or_default().to_owned()
        }
        crate::Route::Draft(id) => s
            .tabs
            .iter()
            .find(|t| t.is_draft() && t.id == *id && on_active(&t.server))
            .map(|t| t.directory.clone())
            .unwrap_or_default(),
        crate::Route::Session { .. } => String::new(),
        crate::Route::Home | crate::Route::Automations => {
            if !s.live() || crate::servers::runtime::is_local_sidecar(active) {
                s.draft_dir().to_owned()
            } else {
                crate::projects::home::selected_directory(s)
                    .or_else(|| crate::start_location::server_directory(s).map(str::to_owned))
                    .unwrap_or_default()
            }
        }
    }
}

/// Reads `dir`'s MCP servers again on `server` without coercing `s` to `&mut dyn McpHost`.
pub fn sync_on(s: &mut App, server: &ServerKey, dir: &str) {
    crate::connect::split::spawn_mcp_job_on(
        s,
        server,
        McpJob::Server {
            delay: Duration::ZERO,
            request: McpRequest::ListServers { dir: dir.to_owned() },
        },
    );
}

impl App {
    /// `dir`'s servers by name, once read, reading `MCP` directly without coercing to `dyn McpHost`.
    pub(crate) fn mcp_servers(&self, dir: &str) -> Option<&[McpServer]> {
        self.kernel.slots.get(&MCP).servers_on(crate::servers::runtime::active(self), dir)
    }

    /// Reads `dir`'s servers again without coercing to `dyn McpHost`.
    pub(crate) fn sync_mcp(&mut self, dir: &str) {
        let server = crate::servers::runtime::active(self).clone();
        sync_on(self, &server, dir);
    }

    /// The toggles in flight in `dir`, which a new session there waits for (`toggling`).
    pub(crate) fn mcp_toggling_in(&self, dir: &str) -> Vec<Attempt> {
        self.kernel.slots.get(&MCP).toggling_in_on(crate::servers::runtime::active(self), dir)
    }

    /// Opens the MCPs dialog on the open session's or draft's folder, or closes it.
    pub fn toggle_mcp_dialog(&mut self, tx: &mut Tx) {
        crate::connect::split::toggle_mcp_dialog(self, tx);
    }
}

/// Kernel feature registration for the MCPs and browser OAuth sign-in dialogs.
pub struct McpFeature;

impl Feature<App> for McpFeature {
    fn id(&self) -> &'static str {
        "feature.mcp"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&MCP);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "mcp.toggle",
                opencode_i18n::key!("command.mcp.toggle"),
                crate::commands::order::MCP_TOGGLE,
                |s, tx| s.toggle_mcp_dialog(tx),
            )
            .describe(opencode_i18n::key!("command.mcp.toggle.description"))
            .slash("mcp")
            .bind_id(Bind::McpToggle.id()),
        );
        use crate::connect::split::{self, SplitOverlay};
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_is_open(|s| split::is_overlay_open(s, SplitOverlay::Mcp))
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    split::render_overlay(s, p, cx, SplitOverlay::Mcp)
                })
                .above(crate::connect::WELCOME_OVERLAY_ID)
                .with_key(|s, ev, tx| split::key_mcp(s, ev, tx))
                // Visually above `connect`, runs after `connect` so an open Connect dialog handles
                // Escape/picker keys ahead of `mcp::key`'s global `Bind::McpToggle` (`mod+;`).
                .after_key(crate::connect::OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SplitOverlay::Mcp)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(SIGN_IN_OVERLAY_ID)
                .with_is_open(|s| split::is_overlay_open(s, SplitOverlay::McpSignIn))
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    split::render_overlay(s, p, cx, SplitOverlay::McpSignIn)
                })
                .above(OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SplitOverlay::McpSignIn)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(SIGN_OUT_OVERLAY_ID)
                .with_is_open(|s| split::is_overlay_open(s, SplitOverlay::McpSignOut))
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    split::render_overlay(s, p, cx, SplitOverlay::McpSignOut)
                })
                .above(OVERLAY_ID)
                .with_dismiss(|s, tx| split::dismiss_overlay(s, tx, SplitOverlay::McpSignOut)),
        );
    }
}

// `--scene mcp-sign-in-long`: a sign-in that failed with an error longer than the dialog, which
// scrolls in it.
#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("mcp-sign-in-long", |s| {
        use std::fmt::Write as _;
        // One buffer for the 30 lines (~70 bytes each), with no `Vec<String>` to join.
        let mut error = String::with_capacity(30 * 72);
        for i in 1..=30 {
            if i > 1 {
                error.push('\n');
            }
            write!(error, "at frame {i}: invalid_grant from https://auth.example.com/token").ok();
        }
        s.mcp_mut().sign_in = Some(sign_in::SignIn::failed_auth_preview(
            String::new(),
            "linear".into(),
            "linear".into(),
            "msi_scene".into(),
            "https://auth.example.com/authorize".into(),
            error,
        ));
    }),
]);
