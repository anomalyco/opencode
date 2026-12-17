//! Desktop host adapter for `opencode-feature-mcp` (`features/mcp`).

pub use opencode_feature_mcp::*;

use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::integration::McpServer;
use opencode_kit::servers::ServerKey;
use rune::machine::Attempt;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::jobs::Apply;
use crate::keymap::Bind;
use crate::pickers::PickerHost as _;

pub(crate) static MCP: Slot<Mcp> = Slot::new();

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
        crate::servers::runtime::active(self).clone()
    }

    fn foreground_server(&self) -> ServerKey {
        if self.live() {
            crate::servers::runtime::desired(self)
        } else {
            crate::servers::runtime::active(self).clone()
        }
    }

    fn active_directory(&self) -> String {
        let active = crate::servers::runtime::active(self);
        let on_active = |server: &ServerKey| !self.live() || crate::servers::runtime::same_peer_key(server, active);
        match &*self.route {
            crate::Route::Session { server, id } if on_active(server) => self
                .session(id)
                .map(|s| s.directory.clone())
                .filter(|d| !d.is_empty())
                .or_else(|| {
                    self.tabs
                        .iter()
                        .find(|t| !t.is_draft() && crate::servers::runtime::same_peer_key(&t.server, server) && t.id == *id)
                        .map(|t| t.directory.clone())
                })
                .unwrap_or_default(),
            crate::Route::Draft(id) => self
                .tabs
                .iter()
                .find(|t| t.is_draft() && t.id == *id && on_active(&t.server))
                .map(|t| t.directory.clone())
                .unwrap_or_default(),
            crate::Route::Session { .. } => String::new(),
            crate::Route::Home | crate::Route::Automations => {
                if !self.live() || crate::servers::runtime::is_local_sidecar(active) {
                    self.draft_dir().to_owned()
                } else {
                    crate::projects::home::selected_directory(self)
                        .or_else(|| crate::start_location::server_directory(self).map(str::to_owned))
                        .unwrap_or_default()
                }
            }
        }
    }

    fn can_write(&self) -> bool {
        App::can_write(self)
    }

    fn is_toggle_bind(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        Bind::McpToggle.matches_tx(ev, tx)
    }

    fn can_toggle_shortcut(&self) -> bool {
        !self.kernel.slots.get(&crate::connect::CONNECT).is_modal_open()
    }

    fn before_dialog_open(&mut self) {
        self.close_picker(false);
        self.composer.focused = false;
    }

    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        if crate::auto_focus_composer(tx) {
            let mcp = self.kernel.slots.get(&MCP);
            self.composer.focused = self.has_composer() && !self.settings_open() && mcp.open.is_none() && mcp.sign_in.is_none();
        }
    }

    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        crate::open_in::open_external(tx, url);
    }

    fn spawn_job(&mut self, job: McpJob) {
        let server = crate::servers::runtime::active(self).clone();
        self.spawn_job_on(&server, job);
    }

    fn spawn_job_on(&mut self, server: &ServerKey, job: McpJob) {
        let target = server.clone();
        match job {
            McpJob::Server { delay, request } => {
                crate::servers::runtime::with_server_no_snap(self, server, |s| {
                    s.job_after(delay, move |srv| {
                        let reply = execute_request(srv, request);
                        Box::new(move |s: &mut App, tx: &mut Tx| apply_reply_on(s, &target, reply, tx)) as Apply
                    });
                });
            }
            McpJob::Timer { delay, reply } => {
                crate::servers::runtime::with_server_no_snap(self, server, |s| {
                    s.job_after(delay, move |_| {
                        Box::new(move |s: &mut App, tx: &mut Tx| apply_reply_on(s, &target, reply, tx)) as Apply
                    });
                });
            }
            McpJob::Defer { reply } => {
                self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    crate::servers::runtime::with_server(s, &target, |s| apply_reply_on(s, &target, reply, tx));
                }) as Apply);
            }
        }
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

impl App {
    /// `dir`'s servers by name, once read.
    pub(crate) fn mcp_servers(&self, dir: &str) -> Option<&[McpServer]> {
        servers(self, dir)
    }

    /// Reads `dir`'s servers again.
    pub(crate) fn sync_mcp(&mut self, dir: &str) {
        sync(self, dir);
    }

    /// The toggles in flight in `dir`, which a new session there waits for (`toggling`).
    pub(crate) fn mcp_toggling_in(&self, dir: &str) -> Vec<Attempt> {
        toggling_in(self, dir)
    }

    /// Opens the MCPs dialog on the open session's or draft's folder, or closes it.
    pub fn toggle_mcp_dialog(&mut self, tx: &mut Tx) {
        toggle_dialog(self, tx);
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
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view::layer(s, p, cx)
                })
                .above(crate::connect::WELCOME_OVERLAY_ID)
                .with_key(|s, ev, tx| key(s, ev, tx))
                // Visually above `connect`, runs after `connect` so an open Connect dialog handles
                // Escape/picker keys ahead of `mcp::key`'s global `Bind::McpToggle` (`mod+;`).
                .after_key(crate::connect::OVERLAY_ID)
                .with_dismiss(|s, tx| close_dialog(s, tx)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(SIGN_IN_OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    sign_in::layer(s, p, cx)
                })
                .above(OVERLAY_ID)
                .with_dismiss(|s, tx| sign_in::close(s, tx)),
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
