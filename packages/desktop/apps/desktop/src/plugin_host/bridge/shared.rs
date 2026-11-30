//! What the host keeps for plugins across their reloads: what the app knows that plugins ask
//! about, and the images they draw. Their stored values are [`super::stores`].

use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Default)]
pub struct Shared {
    pub facts: Facts,
    /// Images and live RGBA frame surfaces plugins handed over or loaded (`images`), drawn from renders too.
    pub images: RefCell<crate::plugin_host::images::Images>,
    /// Managed native video playback handles (`Video` service and `ui.video`).
    pub videos: RefCell<opencode_plugin_runtime::video::Videos>,
    /// Supervised audio clip playback and OS TTS synthesis (`Audio` service).
    pub audio: RefCell<opencode_plugin_runtime::audio::Audio>,
    /// Last laid-out logical sizes `[w, h]` of `ui.surface` elements, keyed by `(plugin, key)`.
    pub surface_sizes: RefCell<HashMap<(String, String), [f32; 2]>>,
}

/// What the app knows that plugins ask about.
#[derive(Default)]
pub struct Facts {
    /// The app's own server's version, once it answered.
    pub server_version: Option<String>,
    /// Contributed servers' versions once they answered healthy, by `<plugin>:<id>`.
    pub health: std::collections::HashMap<String, String>,
}
