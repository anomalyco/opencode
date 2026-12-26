use opencode_local::paths::Paths;
use opencode_service::ts_command::TsCommand;
use opencode_util::{bundle, error, retained};

use super::Context;
use crate::args::UninstallArgs;

pub fn run(_context: &Context, _args: &UninstallArgs) -> error::Result<()> {
    let _guard = Paths::from_env().ok().map(|paths| retained::retain(&paths.tmp, &paths.home, retained::Role::Upgrade));
    // The TypeScript binary replaces this process on Unix, so this process's queued records go first.
    crate::telemetry::flush();
    let command = bundle::unified_server().map(TsCommand::new).map_or_else(TsCommand::from_env, Ok)?;
    super::upgrade::exec_forwarded(&command)
}
