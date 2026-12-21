//! Camera / microphone gate matching official `packages/gui-plugins/src/browser/media-gate.ts`
//! plus passive audio-playback detection (HTMLMediaElement & Web Audio API) for tab hibernation
//! protection without hijacking speaker output via `CefAudioHandler`.
//!
//! Blink reads the capabilities of every microphone before it asks the browser for permission
//! (`UserMediaProcessor::SetupAudioInput`), and on macOS reading them opens the device, so the
//! system would ask whether OpenCode may use it before the site's bar appears. The page's
//! `getUserMedia` therefore asks the pane first through a hidden CDP binding and reaches Blink
//! only after the user's Allow. The engine then lets the same origin's following CEF media
//! request through without a second bar (`TabPrompts::take_media_gate_allow`).
//!
//! Like the passkey gate, every CDP message produced inside a `DevToolsMessageObserver` callback
//! is returned for the ledger's outbox, never sent re-entrantly.

use std::collections::HashSet;
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::Value;

use crate::passkeys::{
    CdpIdAlloc, ContextDelta, ExecutionContextMap, is_context_event, js_quote, parse_binding_call, random_token,
};
use crate::wire::PermissionKind;

/// Internal CDP message IDs (`1_550_000_000..1_575_000_000`, disjoint between `TabPasskeyGate`
/// and `TabClipboardGate`, swallowed by the passkey-range reply check in `cdp_ledger`).
const MEDIA_GATE_ID_BASE: i32 = 1_550_000_000;
pub(crate) const PLAYBACK_MSG: &str = "opencode.playback";

pub fn media_gate_script(binding: &str, answer: &str) -> String {
    let (binding_json, answer_json) = (js_quote(binding, "_b"), js_quote(answer, "_a"));
    format!(
        r#"(() => {{
  const gate = globalThis[{binding_json}]
  if (typeof gate !== "function") return
  delete globalThis[{binding_json}]
  const reflectConstruct = Reflect.construct
  const WeakRefCtor = typeof WeakRef === "function" ? WeakRef : null
  const WeakSetCtor = typeof WeakSet === "function" ? WeakSet : null
  const MediaCtor = typeof HTMLMediaElement === "function" ? HTMLMediaElement : null
  const nowFn = Date.now
  const setTimer = typeof globalThis.setTimeout === "function" ? globalThis.setTimeout.bind(globalThis) : null
  const clearTimer = typeof globalThis.clearTimeout === "function" ? globalThis.clearTimeout.bind(globalThis) : null
  const proto = globalThis.MediaDevices && MediaDevices.prototype
  if (proto && !Object.getOwnPropertyDescriptor(globalThis, {answer_json})) {{
    const original = proto.getUserMedia
    const waiting = new Map()
    let next = 0
    Object.defineProperty(globalThis, {answer_json}, {{
      value: (id, allowed) => {{
        const resolve = waiting.get(id)
        waiting.delete(id)
        if (resolve) resolve(allowed === true)
      }},
    }})
    const getUserMedia = function getUserMedia(constraints) {{
      const audio = !!(constraints && constraints.audio)
      const video = !!(constraints && constraints.video)
      if (!audio && !video) return original.call(this, constraints)
      return new Promise((resolve) => {{
        const id = ++next
        waiting.set(id, resolve)
        gate(JSON.stringify({{ id, audio, video }}))
      }}).then((allowed) =>
        allowed ? original.call(this, constraints) : Promise.reject(new DOMException("Permission denied", "NotAllowedError")),
      )
    }}
    Object.defineProperty(proto, "getUserMedia", {{ value: getUserMedia, writable: true, configurable: true, enumerable: true }})
    for (const name of ["getUserMedia", "webkitGetUserMedia"]) {{
      if (typeof Navigator.prototype[name] !== "function") continue
      const legacy = function (constraints, success, failure) {{
        navigator.mediaDevices.getUserMedia(constraints).then(success, failure)
      }}
      Object.defineProperty(Navigator.prototype, name, {{ value: legacy, writable: true, configurable: true, enumerable: true }})
    }}
  }}
  // Passive audio-playback monitor: WeakRef-backed, zero polling, 250 ms coalescing throttle.
  const mediaRefs = new Set()
  const trackedEls = WeakSetCtor ? new WeakSetCtor() : new Set()
  const audioCtxRefs = new Set()
  let lastEmitted = false
  let desiredPlayback = false
  let lastEmitMs = 0
  let flushTimer = null
  const emitNow = (active) => {{
    if (flushTimer !== null && clearTimer) {{
      clearTimer(flushTimer)
      flushTimer = null
    }}
    if (active === lastEmitted) return
    lastEmitted = active
    lastEmitMs = nowFn()
    try {{
      gate(active ? '{{"playback":true}}' : '{{"playback":false}}')
    }} catch (_) {{}}
  }}
  const scheduleEmit = (active) => {{
    desiredPlayback = active
    if (desiredPlayback === lastEmitted) {{
      if (flushTimer !== null && clearTimer) {{
        clearTimer(flushTimer)
        flushTimer = null
      }}
      return
    }}
    const elapsed = nowFn() - lastEmitMs
    if (!setTimer || elapsed >= 250) {{
      emitNow(desiredPlayback)
      return
    }}
    if (flushTimer === null) {{
      flushTimer = setTimer(() => {{
        flushTimer = null
        emitNow(desiredPlayback)
      }}, 250 - elapsed)
    }}
  }}
  const isAudibleMedia = (el) => {{
    try {{
      return !!el && !el.paused && !el.ended && !el.muted && el.volume > 0
    }} catch (_) {{
      return false
    }}
  }}
  const ctxState = (ctx) => {{
    try {{
      return ctx ? ctx.state : ""
    }} catch (_) {{
      return ""
    }}
  }}
  const recompute = () => {{
    let active = false
    for (const ref of mediaRefs) {{
      const el = WeakRefCtor ? ref.deref() : ref
      if (!el) {{
        mediaRefs.delete(ref)
        continue
      }}
      if (isAudibleMedia(el)) active = true
    }}
    if (!active && audioCtxRefs.size > 0) {{
      for (const ref of audioCtxRefs) {{
        const ctx = WeakRefCtor ? ref.deref() : ref
        if (!ctx) {{
          audioCtxRefs.delete(ref)
          continue
        }}
        const st = ctxState(ctx)
        if (st === "closed") {{
          audioCtxRefs.delete(ref)
        }} else if (st === "running") {{
          active = true
        }}
      }}
    }}
    scheduleEmit(active)
  }}
  const trackEl = (el) => {{
    if (!el || typeof el !== "object") return
    try {{
      if (!trackedEls.has(el)) {{
        trackedEls.add(el)
        mediaRefs.add(WeakRefCtor ? new WeakRefCtor(el) : el)
        const onElEv = (e) => {{
          if (e && (e.type === "play" || e.type === "playing")) {{
            if (WeakRefCtor) {{
              let present = false
              for (const r of mediaRefs) {{
                if (r.deref() === el) {{ present = true; break }}
              }}
              if (!present) mediaRefs.add(new WeakRefCtor(el))
            }} else {{
              mediaRefs.add(el)
            }}
          }}
          recompute()
        }}
        for (const ev of ["play", "playing", "pause", "ended", "emptied", "volumechange"]) {{
          try {{
            el.addEventListener(ev, onElEv, {{ passive: true }})
          }} catch (_) {{}}
        }}
      }}
    }} catch (_) {{}}
    recompute()
  }}
  if (MediaCtor && MediaCtor.prototype && typeof MediaCtor.prototype.play === "function") {{
    const origPlay = MediaCtor.prototype.play
    MediaCtor.prototype.play = function play() {{
      try {{
        if (this instanceof MediaCtor) trackEl(this)
      }} catch (_) {{}}
      return origPlay.apply(this, arguments)
    }}
  }}
  if (typeof document !== "undefined" && document && typeof document.addEventListener === "function") {{
    const onMediaEv = (e) => {{
      try {{
        const t = e && e.target
        if (t && ((MediaCtor && t instanceof MediaCtor) || typeof t.paused === "boolean")) {{
          trackEl(t)
        }}
      }} catch (_) {{}}
    }}
    for (const ev of ["play", "playing", "pause", "ended", "emptied", "volumechange"]) {{
      document.addEventListener(ev, onMediaEv, {{ capture: true, passive: true }})
    }}
  }}
  const wrapAudioCtx = (Ctor) => new Proxy(Ctor, {{
    construct(target, args, newTarget) {{
      const ctx = reflectConstruct(target, args, newTarget)
      audioCtxRefs.add(WeakRefCtor ? new WeakRefCtor(ctx) : ctx)
      try {{
        ctx.addEventListener("statechange", recompute, {{ passive: true }})
      }} catch (_) {{}}
      recompute()
      return ctx
    }},
  }})
  const StdCtx = globalThis.AudioContext
  const WebkitCtx = globalThis.webkitAudioContext
  let stdProxy = null
  if (typeof StdCtx === "function") {{
    try {{
      stdProxy = wrapAudioCtx(StdCtx)
      globalThis.AudioContext = stdProxy
    }} catch (_) {{}}
  }}
  if (typeof WebkitCtx === "function") {{
    try {{
      globalThis.webkitAudioContext = WebkitCtx === StdCtx && stdProxy ? stdProxy : wrapAudioCtx(WebkitCtx)
    }} catch (_) {{}}
  }}
  if (typeof globalThis.addEventListener === "function") {{
    globalThis.addEventListener("pagehide", () => {{
      desiredPlayback = false
      emitNow(false)
    }}, {{ passive: true }})
  }}
}})()"#
    )
}

enum BindingPayload {
    Playback { playback: bool },
    Ask { id: u32, audio: bool, video: bool },
}

// Single-pass map decoder preserving `#[serde(untagged)]` variant order (`Playback`, `Ask`)
// without monomorphizing Serde's `ContentDeserializer`.
impl<'de> Deserialize<'de> for BindingPayload {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};

        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            Playback,
            Id,
            Audio,
            Video,
            #[serde(other)]
            Ignore,
        }

        fn take<'a, A: MapAccess<'a>, T: Deserialize<'a>>(
            slot: &mut Option<T>,
            map: &mut A,
            name: &'static str,
        ) -> Result<(), A::Error> {
            if slot.is_some() {
                return Err(de::Error::duplicate_field(name));
            }
            *slot = Some(map.next_value()?);
            Ok(())
        }

        struct BindingPayloadVisitor;

        impl<'de> Visitor<'de> for BindingPayloadVisitor {
            type Value = BindingPayload;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a media gate binding payload object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut playback = None;
                let mut id = None;
                let mut audio = None;
                let mut video = None;
                while let Some(field) = map.next_key::<Field>()? {
                    match field {
                        Field::Playback => take(&mut playback, &mut map, "playback")?,
                        Field::Id => take(&mut id, &mut map, "id")?,
                        Field::Audio => take(&mut audio, &mut map, "audio")?,
                        Field::Video => take(&mut video, &mut map, "video")?,
                        Field::Ignore => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                if let Some(playback) = playback {
                    return Ok(BindingPayload::Playback { playback });
                }
                if let (Some(id), Some(audio), Some(video)) = (id, audio, video) {
                    return Ok(BindingPayload::Ask { id, audio, video });
                }
                Err(de::Error::custom(
                    "data did not match any variant of untagged enum BindingPayload",
                ))
            }
        }

        deserializer.deserialize_map(BindingPayloadVisitor)
    }
}

pub struct MediaAsk {
    pub origin: Option<String>,
    pub kinds: Vec<PermissionKind>,
    pub allow_msg: String,
    pub deny_msg: String,
}

#[derive(Default)]
pub struct MediaGateOutcome {
    pub consumed: bool,
    pub ask: Option<MediaAsk>,
    pub snap_audible_changed: Option<bool>,
    pub playback_audible_changed: Option<bool>,
}

impl MediaGateOutcome {
    pub fn publish(
        &self,
        tab_id: u64,
        snap: &Mutex<crate::wire::TabSnapshot>,
        out: &crate::output::Output,
        events: &std::sync::mpsc::Sender<crate::Event>,
    ) {
        if self.snap_audible_changed.is_none() && self.playback_audible_changed.is_none() {
            return;
        }
        let mut tab = snap.lock().unwrap();
        if let Some(audible) = self.snap_audible_changed {
            tab.audible = audible;
        }
        if let Some(active) = self.playback_audible_changed {
            tab.playback = if active { crate::wire::Playback::Playing } else { crate::wire::Playback::Idle };
            let _ = events.send(crate::Event::TabMeta {
                tab_id, url: None, title: None, loading: None, audible: Some(active),
            });
        }
        let _ = out.send(crate::wire::EngineMsg::TabUpdate { tab: tab.clone() });
    }
}

#[derive(Default)]
struct ContextState {
    contexts: ExecutionContextMap,
    capture: bool,
    playback_contexts: HashSet<(String, i64)>,
    playing_frames: HashSet<String>,
}

impl ContextState {
    fn is_playback_audible(&self) -> bool { !self.playing_frames.is_empty() || !self.playback_contexts.is_empty() }
    fn is_snap_audible(&self) -> bool { self.capture || self.is_playback_audible() }

    fn track_audible(&mut self, consumed: bool, f: impl FnOnce(&mut Self)) -> MediaGateOutcome {
        let (prev_snap, prev_play) = (self.is_snap_audible(), self.is_playback_audible());
        f(self);
        let (next_snap, next_play) = (self.is_snap_audible(), self.is_playback_audible());
        MediaGateOutcome {
            consumed,
            ask: None,
            snap_audible_changed: (next_snap != prev_snap).then_some(next_snap),
            playback_audible_changed: (next_play != prev_play).then_some(next_play),
        }
    }
}

pub struct TabMediaGate {
    binding: String,
    answer: String,
    cdp: CdpIdAlloc,
    state: Mutex<ContextState>,
}

impl TabMediaGate {
    pub fn new() -> Self {
        Self {
            binding: random_token(),
            answer: random_token(),
            cdp: CdpIdAlloc::new(MEDIA_GATE_ID_BASE, 25_000_000),
            state: Mutex::new(ContextState::default()),
        }
    }

    /// Each frame can have several elements. Only the last frame stopping silences the tab.
    pub fn frame_playback(&self, frame: String, active: bool) -> MediaGateOutcome {
        let mut st = self.state.lock().unwrap();
        st.track_audible(true, |s| {
            if active {
                s.playing_frames.insert(frame);
            } else {
                s.playing_frames.remove(&frame);
            }
        })
    }

    pub fn set_capture(&self, active: bool) -> Option<bool> {
        let mut st = self.state.lock().unwrap();
        st.track_audible(false, |s| s.capture = active).snap_audible_changed
    }

    pub fn reset_audible(&self) -> (bool, bool) {
        let mut st = self.state.lock().unwrap();
        let was = (st.is_snap_audible(), st.is_playback_audible());
        st.capture = false;
        st.playback_contexts.clear();
        st.playing_frames.clear();
        was
    }

    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        self.cdp.attach_pair(&self.binding, media_gate_script(&self.binding, &self.answer), session_id)
    }

    /// `Runtime.addBinding` re-sent after any `Runtime.disable` (V8 drops `globalBindings`, #438).
    pub fn binding_msg(&self, session_id: Option<&str>) -> String {
        self.cdp.add_binding(&self.binding, session_id)
    }

    fn answer_msg(&self, ask_id: u32, allowed: bool, context_id: i64, session_id: Option<&str>) -> String {
        self.cdp.call_global(&self.answer, &format!("{ask_id}, {allowed}"), context_id, session_id)
    }

    pub fn observe_event(&self, method: &str, params: &Value, session_id: Option<&str>) -> MediaGateOutcome {
        let sid = session_id.unwrap_or("");
        if is_context_event(method) {
            let mut st = self.state.lock().unwrap();
            return st.track_audible(false, |st| match st.contexts.on_event(method, params, sid) {
                Some(ContextDelta::Detached(d)) => st.playback_contexts.retain(|(s, _)| s != d),
                Some(ContextDelta::Destroyed(id)) => { st.playback_contexts.remove(&(sid.to_owned(), id)); }
                Some(ContextDelta::Cleared) => st.playback_contexts.retain(|(s, _)| s != sid),
                _ => {}
            });
        }
        let Some(call) = parse_binding_call::<BindingPayload>(method, params, &self.binding, 256) else {
            return MediaGateOutcome::default();
        };
        match call {
            Ok((ctx_id, _, BindingPayload::Playback { playback })) => {
                let mut st = self.state.lock().unwrap();
                st.track_audible(true, |st| {
                    let key = (sid.to_owned(), ctx_id);
                    if playback { st.playback_contexts.insert(key); } else { st.playback_contexts.remove(&key); }
                })
            }
            Ok((ctx_id, _, BindingPayload::Ask { id, audio, video })) if id != 0 && (audio || video) => {
                let origin = {
                    let st = self.state.lock().unwrap();
                    st.contexts.non_opaque_origin(sid, ctx_id)
                };
                let kinds = [(video, PermissionKind::Camera), (audio, PermissionKind::Microphone)]
                    .into_iter()
                    .filter_map(|(on, k)| on.then_some(k))
                    .collect();
                let (allow_msg, deny_msg) = (self.answer_msg(id, true, ctx_id, session_id), self.answer_msg(id, false, ctx_id, session_id));
                MediaGateOutcome {
                    consumed: true,
                    ask: Some(MediaAsk { origin, kinds, allow_msg, deny_msg }),
                    ..Default::default()
                }
            }
            _ => MediaGateOutcome { consumed: true, ..Default::default() },
        }
    }
}
