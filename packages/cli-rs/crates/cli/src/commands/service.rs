//! Service commands operate on the registration for the selected channel.

use std::path::PathBuf;
use std::sync::Arc;

use opencode_api::client::Client;
use opencode_api::generated::{
    ConfigEntry, ConfigEntryDocumentInfoPoliciesItemAction, ConfigEntryDocumentInfoPoliciesItemEffect, ConfigGetInput,
    LocationQueryInput,
};
use opencode_api::transport::{Reqwest, Transport};
use opencode_local::channel::Channels;
use opencode_local::paths::Paths;
use opencode_local::registration;
use opencode_local::service_config::{Edit, ServiceConfig};
use opencode_service::connect::{self, Env};
use opencode_service::delegate;
use opencode_service::discover::{self, Found};
use opencode_service::probe::{self, Decision};
use opencode_service::stop::{self, Poll, Pty};
use opencode_service::ts_command::TsCommand;
use opencode_util::{bail, error};

use super::Context;
use super::client::block_on;
use crate::args::{ServiceArgs, ServiceCommand};
use crate::output::{Exit, print};

pub fn run(_context: &Context, args: &ServiceArgs) -> error::Result<()> {
    let Some(command) = &args.command else { return crate::help::print(&["service"]) };
    let local = Local::from_env()?;
    match command {
        ServiceCommand::Start => {
            local.config().read()?;
            print(&(block_on(local.ensure())??.service.endpoint.url + "\n"))
        }
        ServiceCommand::Restart(restart) => {
            local.config().read()?;
            print(&(block_on(local.restart(restart.handoff))?? + "\n"))
        }
        ServiceCommand::Status => {
            let found = block_on(local.discover())?;
            print(&(found.map_or("stopped".into(), |found| found.service.endpoint.url) + "\n"))
        }
        ServiceCommand::Stop => block_on(local.stop())?,
        ServiceCommand::Get(get) => print(&(local.config().get(get.key.as_deref(), get.name.as_deref())? + "\n")),
        ServiceCommand::Set(set) => {
            let edit = Edit::set(&set.key, &set.value, set.env_value.as_deref())?;
            if edit.needs_tunnel() {
                block_on(local.assert_remote_allowed(None))??;
                local.config().read()?;
                // The TS command creates the tunnel in the foreground, then stops the service and writes
                // the route; a tunnel that cannot be created leaves remote access off.
                let child = delegate::enable_remote(&TsCommand::from_env()?)?;
                let status = crate::signals::wait_child("enable remote access", child, false)?;
                return match delegate::exit_code(status) {
                    0 => Ok(()),
                    code => Err(Exit(u8::try_from(code).unwrap_or(1)).into()),
                };
            }
            local.edit(&edit)
        }
        ServiceCommand::Unset(unset) => local.edit(&Edit::unset(&unset.key, unset.name.as_deref())?),
    }
}

/// The paths, environment, and channel the service commands work in.
pub struct Local {
    pub paths: Paths,
    pub env: Env,
    pub channel: String,
    transport: Arc<dyn Transport>,
}

impl Local {
    pub fn from_env() -> error::Result<Self> {
        Ok(Self::new(Paths::from_env()?, Env::from_env()))
    }

    pub fn new(paths: Paths, env: Env) -> Self {
        let channel = Channels::from_vars(|name| match name {
            "OPENCODE_CHANNEL" => env.channel.clone().map(Into::into),
            _ => None,
        })
        .channel;
        Self { paths, env, channel, transport: Arc::new(Reqwest::default()) }
    }

    pub fn config(&self) -> ServiceConfig {
        ServiceConfig::new(&self.paths, &self.channel)
    }

    pub fn transport(&self) -> Arc<dyn Transport> {
        self.transport.clone()
    }

    /// The ready service this client would use (`Service.discover` without a version).
    pub async fn discover(&self) -> Option<Found> {
        discover::discover(self.transport.as_ref(), &self.paths, self.env.channel.as_deref()).await.ok()
    }

    /// A ready service, started quietly when none runs (`Service.ensure`).
    pub async fn ensure(&self) -> error::Result<Found> {
        Ok(connect::reconnect(self.transport.clone(), &self.paths, &self.env).await?)
    }

    /// `ServiceConfig.assertRemoteAllowed`: fails when a policy turns remote access off. `client` is the service's, else
    /// the ready one registered for this channel, whose setting the TS setter changes (a service of another channel
    /// has its own policy); with none there is no policy to ask. It starts nothing and changes nothing, so it runs
    /// before the consent, the tunnel and the restart.
    pub async fn assert_remote_allowed(&self, client: Option<&Client>) -> error::Result<()> {
        let running = match client {
            Some(client) => client.clone(),
            None => {
                let Some(info) = registration::read(&self.file()) else { return Ok(()) };
                let probe = probe::probe(self.transport.as_ref(), &info, probe::REQUEST_TIMEOUT).await;
                match probe.service.filter(|service| probe::decide(service, None) == Decision::Reuse) {
                    Some(service) => service.endpoint.client(self.transport())?,
                    None => return Ok(()),
                }
            }
        };
        let directory = Some(self.paths.config.to_string_lossy().into_owned());
        let entries = running.config_get(&ConfigGetInput { location: Some(LocationQueryInput { directory }) }).await?;
        if remote_denied(&entries) {
            bail!("Blocked by configuration policy: remote access is turned off");
        }
        Ok(())
    }

    /// The registration stopped or restarted: the discovered service's, else one that is still starting, else the
    /// client channel's.
    async fn resolved_file(&self) -> PathBuf {
        match discover::discover(self.transport.as_ref(), &self.paths, self.env.channel.as_deref()).await {
            Ok(found) => found.file,
            Err(missing) => missing.pending.unwrap_or_else(|| self.file()),
        }
    }

    /// `Service.stop`. No explicit daemon shutdown: stopping without a handoff drops the daemon's owner, which stops
    /// it with its processes.
    pub async fn stop(&self) -> error::Result<()> {
        let file = self.resolved_file().await;
        stop::stop(self.transport.clone(), &file, Pty::Clear, Poll::default()).await?;
        Ok(())
    }

    /// `Service.restart`: stops the discovered service and starts its replacement at the same registration, handing
    /// persistent terminals over unless `handoff` is off.
    async fn restart(&self, handoff: bool) -> error::Result<String> {
        let file = self.resolved_file().await;
        let pty = if handoff { Pty::Handoff } else { Pty::Clear };
        let found = connect::restart(self.transport.clone(), &self.paths, &self.env, &file, pty).await?;
        Ok(found.service.endpoint.url)
    }

    /// `ServiceConfig.set` or `unset` for every key but `remote true`: validates the existing config first,
    /// stops the service when TS does, then writes the file.
    pub fn edit(&self, edit: &Edit) -> error::Result<()> {
        self.config().read()?;
        if edit.stops_service() {
            block_on(self.stop())??;
        }
        self.config().apply(edit)?;
        Ok(())
    }

    fn file(&self) -> PathBuf {
        registration::Files::new(&self.paths, &self.channel).file
    }
}

/// Whether the statement on `experimental.server.pair` that counts denies it: the first config file that has one wins,
/// and in a file its last. Its resource is any pattern that matches `*`.
fn remote_denied(entries: &[ConfigEntry]) -> bool {
    let any = |pattern: &str| {
        !pattern.is_empty() && pattern.bytes().all(|b| b"*?".contains(&b)) && pattern.matches('?').count() < 2
    };
    let mut documents = entries.iter().filter_map(|entry| match entry {
        ConfigEntry::Document(document) => document.info.policies.as_ref(),
        _ => None,
    });
    let policy = documents.find_map(|policies| {
        policies.iter().rev().find(|policy| {
            policy.action == ConfigEntryDocumentInfoPoliciesItemAction::ExperimentalServerPair && any(&policy.resource)
        })
    });
    policy.is_some_and(|policy| policy.effect == ConfigEntryDocumentInfoPoliciesItemEffect::Deny)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_file_with_a_statement_on_pairing_decides_and_in_it_the_last() {
        let pair = |resource: &str, effect: &str| serde_json::json!({ "action": "experimental.server.pair", "resource": resource, "effect": effect });
        let (allow, deny) = (pair("*", "allow"), pair("**?", "deny"));
        for (files, denied) in [
            (vec![vec![], vec![deny.clone()], vec![allow.clone()]], true),
            (vec![vec![deny.clone(), allow.clone()], vec![deny.clone()]], false),
            (vec![vec![pair("phone", "deny"), pair("??", "deny")]], false),
        ] {
            let documents: Vec<_> = files
                .iter()
                .map(|policies| serde_json::json!({ "type": "document", "info": { "policies": policies } }))
                .collect();
            let entries: Vec<ConfigEntry> = serde_json::from_value(documents.into()).unwrap();
            assert_eq!(remote_denied(&entries), denied, "{files:?}");
        }
    }
}
