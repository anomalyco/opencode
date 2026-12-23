//! Passive playback edges for ordinary tabs. No CDP, polling or replacement of page APIs.
//! The native callback stays in the closure and reports only a boolean for its own frame.

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, Frame, ImplFrame, ImplListValue, ImplProcessMessage, ImplV8Context,
    ImplV8Handler, ImplV8Value, V8Context, V8Handler, V8Value, WrapV8Handler, sys, wrap_v8_handler,
};

const LISTEN: &str = r#"((report) => {
  const sources = new Set()
  const watched = new WeakSet()
  let playing = false
  function update() {
    let active = false
    for (const ref of sources) {
      const el = ref.deref()
      if (!el || el.paused || el.ended || el.error || el.muted || !el.volume || el.readyState < 3) {
        sources.delete(ref)
        if (el) watched.delete(el)
      } else {
        active = true
      }
    }
    if (active === playing) return
    playing = active
    report(active)
  }
  function media(event) {
    const el = event.target
    if (!event.isTrusted || !(el instanceof HTMLMediaElement)) return
    if (!watched.has(el) && !el.paused) {
      watched.add(el)
      sources.add(new WeakRef(el))
      // A removed element can finish or pause after it leaves the document.
      el.addEventListener("pause", update, {passive: true})
      el.addEventListener("ended", update, {passive: true})
    }
    update()
  }
  for (const name of ["playing", "pause", "ended", "emptied", "volumechange", "waiting", "error"]) {
    document.addEventListener(name, media, {capture: true, passive: true})
  }
  addEventListener("pagehide", () => {
    if (playing) report(false)
    playing = false
  }, {passive: true})
  addEventListener("pageshow", update, {passive: true})
})"#;

wrap_v8_handler! {
    struct PlaybackHandler;
    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            if let Some([Some(active)]) = arguments
                && active.is_bool() != 0
                && let Some(frame) = cef::v8_context_get_current_context().and_then(|c| c.frame())
                && let Some(mut msg) = cef::process_message_create(Some(&crate::media_gate::PLAYBACK_MSG.into()))
                && let Some(args) = msg.argument_list()
            {
                args.set_bool(0, active.bool_value());
                frame.send_process_message(sys::cef_process_id_t::PID_BROWSER.into(), Some(&mut msg));
            }
            1
        }
    }
}

pub(super) fn install(browser: Option<&Browser>, frame: Option<&Frame>, context: Option<&V8Context>) {
    let (Some(frame), Some(ctx)) = (frame, context) else { return };
    if !super::is_main_world(frame, ctx) || super::is_extension_tree(browser, frame) || ctx.enter() == 0 {
        return;
    }
    let (mut installer, mut exception) = (None, None);
    if ctx.eval(
        Some(&CefString::from(LISTEN)),
        Some(&CefString::from("opencode-playback.js")),
        1,
        Some(&mut installer),
        Some(&mut exception),
    ) != 0
        && let Some(install) = installer.filter(|v| v.is_function() != 0)
        && let Some(report) = cef::v8_value_create_function(Some(&"playback".into()), Some(&mut PlaybackHandler::new()))
    {
        let _ = install.execute_function(None, Some(&[Some(report)]));
    }
    let _ = ctx.exit();
}
