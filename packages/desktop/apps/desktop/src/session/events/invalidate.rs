//! SSE catalog and resource invalidations (`packages/client/src/solid/data.ts:346-356,1460-1588`).

use rune::Tx;
use serde_json::Value;

use crate::{App, Source};

impl App {
    /// Invalidates and schedules refreshes for server-scoped catalogs, slash commands, mentions,
    /// extensions, MCP server lists, and terminal shell detection on `*.updated` / `credential.*` /
    /// `mcp.status.changed` SSE events.
    pub(super) fn invalidate_catalogs_on_event(&mut self, ty: &str, data: &Value, mut tx: Option<&mut Tx>) -> bool {
        if !matches!(
            ty,
            "provider.updated"
                | "model.updated"
                | "config.updated"
                | "credential.updated"
                | "credential.switched"
                | "integration.updated"
                | "command.updated"
                | "skill.updated"
                | "reference.updated"
                | "agent.updated"
                | "shell-select.updated"
                | "env_secret.updated"
                | "mcp.status.changed"
        ) {
            return false;
        }
        if let Source::Live { server, .. } = rune::Tracked::untracked(&self.source) {
            server.invalidate_inflight_gets();
        }
        let mut changed = false;
        let loc = data["eventLocation"]["directory"].as_str();
        let server = crate::servers::runtime::active(self).clone();
        let server_dir = crate::start_location::server_directory(self).map(str::to_owned);
        let active_dir = crate::connect::ConnectHost::agent_directory(self);
        let now = *self.clock;

        let lists: &[crate::connect::PickerList] = match ty {
            "provider.updated" => &[
                crate::connect::PickerList::Providers,
                crate::connect::PickerList::Models,
            ],
            "model.updated" => &[crate::connect::PickerList::Models],
            "config.updated" => &[
                crate::connect::PickerList::Config,
                crate::connect::PickerList::Providers,
                crate::connect::PickerList::Models,
            ],
            "agent.updated" => &[crate::connect::PickerList::Agents],
            _ => &[],
        };
        if !lists.is_empty() {
            // Scope catalog invalidation and debounced refetches per directory
            // (`packages/app/src/runtime/server/sync.tsx:163`,
            // `packages/client/src/solid/data.ts:346-356,1460-1528`).
            // Config and provider updates can also change the available model catalog,
            // so coalesce Providers/Models refetches alongside them (unchanged payloads
            // deduplicate by content_id with zero UI churn).
            for &list in lists {
                if crate::connect::picker_reads::on_updated(self, list, loc, server_dir.as_deref(), now, tx.as_deref_mut()) {
                    changed = true;
                }
            }
            if ty == "agent.updated" {
                self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&server, loc, crate::servers::runtime::same_peer_key);
            }
        }
        if matches!(ty, "credential.updated" | "credential.switched" | "integration.updated") {
            // `packages/client/src/solid/data.ts:1489-1520, 1572-1588`
            if crate::connect::on_credential_or_integration_updated(
                self,
                loc,
                server_dir.as_deref(),
                active_dir.as_deref(),
                now,
                tx,
            ) {
                changed = true;
            }
            crate::settings::on_invalidate(self, crate::settings::SettingsInvalidation::GoUsage(&server));
        }
        if ty == "command.updated" {
            // Refresh composer slash commands on both location-scoped and locationless deferred
            // plugin registrations (`packages/client/src/solid/data.ts:1522-1540`, `opencode#66813`).
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&server, loc);
            crate::automations::source::invalidate_commands(self, &server, loc, false);
            changed = true;
        }
        if ty == "skill.updated" {
            self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&server, loc, crate::servers::runtime::same_peer_key);
            crate::settings::on_invalidate(self, crate::settings::SettingsInvalidation::SkillUpdated(loc));
            changed = true;
        }
        if ty == "reference.updated" {
            // `packages/client/src/solid/data.ts:1569-1571`
            self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_catalog(&server, loc, crate::servers::runtime::same_peer_key);
            changed = true;
        }
        if ty == "config.updated" {
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.invalidate(&server, None);
            crate::settings::on_invalidate(self, crate::settings::SettingsInvalidation::ConfigUpdated(loc));
            crate::automations::source::invalidate_commands(self, &server, None, true);
        }
        if ty == "env_secret.updated" {
            crate::settings::on_invalidate(self, crate::settings::SettingsInvalidation::SecretsUpdated);
            changed = true;
        }
        if ty == "mcp.status.changed" {
            // Re-read the MCP lists already loaded for the event's location, plus the server's
            // default list that Settings › Extensions merges in
            // (`packages/client/src/solid/data.ts:1647-1655`).
            let dirs: Vec<String> = self
                .kernel
                .slots
                .try_untracked(&crate::mcp::MCP)
                .map(|mcp| {
                    mcp.iter_servers()
                        .filter(|&(s, dir, _)| *s == server && (dir.is_empty() || loc.is_none_or(|l| l == dir)))
                        .map(|(_, dir, _)| dir.to_owned())
                        .collect()
                })
                .unwrap_or_default();
            for dir in &dirs {
                self.sync_mcp(dir);
            }
        }
        if matches!(ty, "config.updated" | "shell-select.updated") {
            // Re-read `GET /api/config` + `GET /api/config/shell` on next terminal launch
            // (`packages/core/src/shell/select.ts:190-200`).
            let base = match &*self.source {
                Source::Live { server, .. } => Some(server.base.as_str()),
                Source::Fixture => None,
            };
            crate::terminal::invalidate_terminal_shell(self, base);
        }
        changed
    }
}