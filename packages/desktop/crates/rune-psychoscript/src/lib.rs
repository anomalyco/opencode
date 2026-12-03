//! Pure-Rust PsychoScript (JavaScript) plugin engine for Rune UIs.
//!
//! A [`Script`] is one sandboxed PsychoScript VM whose `init.js` returns an exports object (or
//! render function) that builds `rune::El` nodes directly via `@rune/ui`, schedules async work on
//! Rune's frame clock with native JS `Promise` / `async` / `await`, and supports hot reload.

#![forbid(unsafe_code)]

pub mod bridge;
mod card;
mod data;
mod error;
mod functions;
mod handle;
mod options;
mod require;
mod script;
mod scroll;
mod sources;
mod task;
mod ui;
mod vm;
#[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
mod watch;
mod workers;

pub use bridge::{DirectArgs, FnHandle, HostCtx, Key, Session, Val, ValHandle};
pub use data::Data;
pub use error::{ErrorKind, JsError, JsResult, ScriptError};
pub use handle::{JsCtx, JsFn, JsObj, JsRuntime, JsVal, Record};
pub use options::{ScriptOptions, Shadows};
pub use psychoscript;
pub use script::{LogLevel, LogLine, Metrics, Reload, Script};
pub use sources::{Compiled, ENTRY, Sources};
pub use ui::host::{Handler, HostNode, NodeArgs, Press, Prop};
pub use ui::props::prop_names;
pub use ui::{Palette, default_palette};
pub use vm::Host;
pub use workers::{Completer, spawn_blocking};
