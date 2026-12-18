//! OpenCode Drive's simulation frontend endpoint for a Rune app.
//!
//! With `OPENCODE_DRIVE` set, OpenCode's frontends serve the simulation protocol
//! (`packages/protocol/src/simulation.ts` and its surface modules in `anomalyco/opencode`) on the drive manifest's UI
//! endpoint, so OpenCode Drive can type, press, click and read them. This crate does that for any
//! [`rune::Runtime`]: it runs the runtime headless on the wall clock, feeds requests into Rune's
//! input routing, answers `ui.state` and `ui.snapshot` from the element tree, and `ui.captureImage`
//! with the runtime's pixels, rendered offscreen.
//!
//! The endpoint declares the image surface: coordinates and sizes are logical points where a
//! terminal frontend has cells, and it records video through `ui.recording.finish`.
//!
//! ```no_run
//! # fn view(_: &(), _: &mut rune::Cx<()>) -> rune::El { rune::el() }
//! let Some(manifest) = rune_drive::Manifest::from_env() else { return };
//! let manifest = manifest.expect("a drive manifest");
//! let drive = rune_drive::Drive::start(manifest, "1.0.0".into()).expect("the drive endpoint");
//! let env = rune::Env::new(drive.manifest().dark, drive.manifest().scale);
//! let mut rt = rune::Runtime::new((), view, drive.manifest().size, env);
//! rt.set_live_waker(drive.waker());
//! drive.run(rt, rune_drive::TurnScope::none(), |_| {});
//! ```

#![forbid(unsafe_code)]

mod capture;
mod host;
mod inspect;
mod keys;
mod manifest;
mod protocol;
mod server;
mod video;

pub use host::{Drive, TurnScope};
pub use manifest::{Manifest, Recording};
