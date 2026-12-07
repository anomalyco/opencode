//! `upgrade` prints how to update this build and exits with status 1.

use opencode_util::error;

use super::Context;
use crate::args::UpgradeArgs;
use crate::help::VERSION;

pub fn run(_context: &Context, _args: &UpgradeArgs) -> error::Result<()> {
    eprint!("{}", message(VERSION));
    Err(crate::output::Exit(1).into())
}

/// What `upgrade` says in a build of `version`.
fn message(version: &str) -> &'static str {
    if version == "local" {
        return "This opencode-native is a source build; rebuild it to update it.\n\
                `opencode upgrade` updates a separate TypeScript install, not this one.\n";
    }
    "opencode-native does not update itself. Download the newest release whose tag starts with cli-rs-v from\n\
     https://github.com/anomalyco/opencode/releases and replace this one's whole folder: opencode-native and the\n\
     opencode beside it must be the same version.\n\
     `opencode upgrade` updates a separate TypeScript install, not this one.\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected (native-upgrade): a release says where the next one is; a source build is rebuilt.
    #[test]
    fn upgrade_says_how_this_build_is_updated() {
        assert!(message("local").starts_with("This opencode-native is a source build; rebuild it"));
        assert!(message("0.1.0").contains("https://github.com/anomalyco/opencode/releases"));
    }
}
