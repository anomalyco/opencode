//! Device discovery, recording, and buffer retrieval for plugin microphones.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, atomic::AtomicBool};

use rune_psychoscript::{Completer, Data};

use super::{Audio, CaptureConfig, CaptureLevel};
use super::capture::CaptureEvent;
#[cfg(not(target_arch = "wasm32"))]
use super::capture::{
    CaptureEffect, CaptureState, encode_capture, list_input_devices, run_capture_effect,
    start_platform_capture, step_capture,
};
#[cfg(not(target_arch = "wasm32"))]
use super::push_signal;

impl Audio {
    /// Lists available microphone input devices off the UI thread (`Audio:ListInputDevicesAsync`).
    pub fn list_input_devices(&self, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        done.complete(Data::List(Vec::new()));
        #[cfg(not(target_arch = "wasm32"))]
        self.spawn_completer_task("plugin-audio-devices", done, Data::List(Vec::new()), || {
            Data::List(
                list_input_devices()
                    .into_iter()
                    .map(|d| {
                        crate::js::map([
                            ("id", Data::String(d.id)),
                            ("name", Data::String(d.name)),
                            ("isDefault", Data::Bool(d.is_default)),
                        ])
                    })
                    .collect(),
            )
        });
    }

    /// Begins supervised microphone capture off the UI thread (`Audio:StartCaptureAsync`).
    pub fn start_capture(&mut self, plugin: &str, vm: Option<u64>, opts: CaptureConfig, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, opts);
            done.complete(Data::Nil);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.next_id += 1;
            let id = self.next_id;
            let cancel = Arc::new(AtomicBool::new(false));
            let eff = step_capture(
                &mut self.capture,
                CaptureEvent::BeginStart {
                    id,
                    plugin: plugin.to_owned(),
                    vm,
                    opts: opts.clone(),
                    cancel: cancel.clone(),
                    started_done: done,
                },
            );
            if matches!(eff, CaptureEffect::RejectStart(_)) {
                run_capture_effect(eff);
                return;
            }
            run_capture_effect(eff);
            let started = self.started_captures.clone();
            let has_pending = self.has_pending.clone();
            let waker = self.waker.clone();
            let cap_waker = self.waker.clone();
            if rune::task::spawn("plugin-audio-cap-init", move || {
                push_signal(&started, &has_pending, (id, start_platform_capture(opts, cancel, cap_waker)));
                if let Some(w) = waker {
                    w();
                }
            })
            .is_err()
            {
                self.apply_capture(CaptureEvent::Started {
                    id,
                    session: Err("failed to spawn capture worker".to_owned()),
                });
            }
        }
    }

    /// Stops capture `capture_id` owned by `plugin` and completes `done` with a buffer token.
    pub fn stop_capture(&mut self, plugin: &str, vm: Option<u64>, capture_id: u64, done: Completer) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, vm, capture_id);
            done.complete(Data::Nil);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let eff = step_capture(&mut self.capture, CaptureEvent::StopOwned { plugin: plugin.to_owned(), capture_id });
            match eff {
                CaptureEffect::Encode { samples, opts } => {
                    self.next_id += 1;
                    let token = self.next_id;
                    let buffers = self.pending_buffers.clone();
                    let owner = plugin.to_owned();
                    self.spawn_completer_task("plugin-audio-encode", done, Data::Nil, move || {
                        let bytes = encode_capture(&samples, &opts);
                        buffers.lock().unwrap_or_else(|e| e.into_inner()).insert(token, owner, vm, bytes);
                        Data::Integer(token as i64)
                    });
                }
                other => {
                    run_capture_effect(other);
                    done.complete(Data::Nil);
                }
            }
        }
    }

    /// Retrieves and removes an encoded capture buffer queued by [`stop_capture`].
    pub fn take_capture_buffer(&mut self, plugin: &str, token: u64) -> Option<Vec<u8>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, token);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pending_buffers.lock().unwrap_or_else(|e| e.into_inner()).take(plugin, token)
        }
    }

    pub fn cancel_capture(&mut self, plugin: &str, capture_id: u64) {
        self.apply_capture(CaptureEvent::CancelOwned { plugin: plugin.to_owned(), capture_id });
    }

    pub fn is_capturing(&self, plugin: &str, capture_id: u64) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (plugin, capture_id);
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(
                &self.capture,
                CaptureState::Capturing { id, plugin: p, session, .. }
                    if *id == capture_id && p == plugin && !session.is_ended()
            )
        }
    }

    /// Drains live normalized RMS level updates emitted since the previous poll.
    pub fn take_level_updates(&mut self) -> Vec<CaptureLevel> {
        #[cfg(target_arch = "wasm32")]
        {
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::mem::take(&mut self.level_updates)
        }
    }
}
