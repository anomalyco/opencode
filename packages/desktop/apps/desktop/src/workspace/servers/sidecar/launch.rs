//! Which executable starts the background service.
//!
//! The bundled CLI is staged into the app data folder and normally runs from there. Some Windows
//! profiles refuse to run programs from that folder (AppLocker or Software Restriction Policies),
//! so spawning the staged copy fails and the service never starts. Then the executable shipped in
//! the installation starts the service instead. A service that did spawn and then exited, such as
//! one that lost its port, is reported by the contender pool and never switches the executable.
//! Mirrors the spawn-failure fallback of the previous desktop's `background-service.ts`.

/// The executable the next contender is spawned from.
pub(super) enum Launch<'a> {
    /// The staged copy, with the bundled executable to use when it cannot be spawned.
    Staged { command: &'a [String], bundled: Option<&'a [String]> },
    /// The bundled executable, after the staged copy failed to spawn.
    Bundled { command: &'a [String] },
}

impl<'a> Launch<'a> {
    pub(super) fn new(command: &'a [String], bundled: Option<&'a [String]>) -> Self {
        Self::Staged { command, bundled }
    }

    pub(super) fn command(&self) -> &'a [String] {
        match self {
            Self::Staged { command, .. } | Self::Bundled { command } => command,
        }
    }

    /// Switches to the bundled executable after a failed spawn. False when there is none to try,
    /// or it already failed too.
    pub(super) fn spawn_failed(&mut self) -> bool {
        let Self::Staged { bundled: Some(command), .. } = *self else { return false };
        *self = Self::Bundled { command };
        true
    }
}
