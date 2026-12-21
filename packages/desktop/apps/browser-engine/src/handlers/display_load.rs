//! CEF display (`TabDisplayHandler`) and load (`TabLoadHandler`) callbacks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    Browser, CefString, CefStringList, CursorInfo, CursorType, DisplayHandler, Errorcode, Frame,
    ImplBrowser, ImplDisplayHandler, ImplFrame, ImplLoadHandler, LoadHandler, TransitionType,
    WrapDisplayHandler, WrapLoadHandler, sys, wrap_display_handler, wrap_load_handler,
};

use super::{
    block_device_guards_for_browser, cef_frame_id, emit_refused, emit_tab_meta, emit_web_nav,
};
use crate::output::Output;
use crate::wire::{CursorKind, EngineMsg, TabSnapshot};

/// The native cursor CEF hands `OnCursorChange` (unused: the app draws its own cursor).
#[cfg(windows)]
type NativeCursor = sys::HCURSOR;
#[cfg(target_os = "linux")]
type NativeCursor = sys::cef_cursor_handle_t;
#[cfg(target_os = "macos")]
type NativeCursor = *mut u8;

wrap_display_handler! {
    pub struct TabDisplayHandler {
        tab_id: u64,
        preview: Option<Arc<crate::preview::PreviewGrant>>,
        snap: Arc<Mutex<TabSnapshot>>,
        prompts: Arc<crate::prompts::TabPrompts>,
        media_gate: Arc<crate::media_gate::TabMediaGate>,
        permissions: Arc<crate::permissions::PermissionTracker>,
        context_scope_id: Option<String>,
        favicon: Arc<crate::favicon::TabFavicon>,
        notification_gate: Option<Arc<crate::notification_gate::TabNotificationGate>>,
        out_tx: Output,
        events: Sender<crate::Event>,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if let Some(f) = frame.as_deref()
                && f.is_main() != 1
            {
                if let Some(u) = url {
                    emit_web_nav(&self.events, self.tab_id, Some(f), u.to_string(), crate::extensions::web_nav::WebNavKind::AddressChanged);
                }
                return;
            }
            if let Some(url) = url {
                let raw = url.to_string();
                let url = self.preview.as_ref().map_or(raw.clone(), |g| g.sanitize_reported_url(&raw));
                // Guard 2 (commit-side eviction): run BEFORE locking `self.snap` so `stop_load()` /
                // `load_url("about:blank")` can never re-enter `on_loading_state_change` under lock,
                // and `snap.url` never reports the refused granted URL.
                if self.context_scope_id.is_none()
                    && self.preview.is_none()
                    && self.prompts.agent_driven.load(Ordering::Acquire)
                    && self.permissions.has_inherited_default_grant(&url)
                {
                    if let Some(gate) = &self.notification_gate {
                        gate.clear_committed();
                    }
                    if let Some(b) = browser.as_deref().cloned() {
                        let _ = crate::cef_runtime::post_ui_task(move || {
                            b.stop_load();
                            if let Some(f) = b.main_frame() {
                                f.load_url(Some(&CefString::from("about:blank")));
                            }
                        });
                    }
                    let _ = self.out_tx.send(EngineMsg::ControlledPermissionRefused {
                        tab_id: self.tab_id,
                        url: Some(url),
                    });
                    return;
                }
                if let Some(gate) = &self.notification_gate {
                    let fid = frame
                        .as_deref()
                        .map(cef_frame_id)
                        .filter(|id| !id.is_empty())
                        .or_else(|| {
                            browser
                                .as_deref()
                                .and_then(|b| b.main_frame())
                                .map(|f| cef_frame_id(&f))
                        })
                        .unwrap_or_default();
                    gate.on_main_address_change(&fid, &url);
                }
                let mut s = self.snap.lock().unwrap();
                // Chromium's error page commits the failed address; another address is another document.
                if s.url != url {
                    let old_origin = crate::prompts::origin_of(&s.url);
                    let new_origin = crate::prompts::origin_of(&url);
                    let origin_changed = old_origin != new_origin;
                    s.load_error = None;
                    self.favicon.on_navigation(&mut s, origin_changed);
                    self.prompts.clear_auth_on_nav(self.tab_id, &self.out_tx);
                    if origin_changed {
                        self.prompts.clear_permissions_on_origin_change(
                            self.tab_id,
                            new_origin.as_deref(),
                            &self.out_tx,
                        );
                        self.permissions.on_origin_changed(
                            self.context_scope_id.as_deref(),
                            self.tab_id,
                            new_origin.as_deref(),
                        );
                    }
                    if self.context_scope_id.is_some()
                        && let Some(orig) = new_origin.as_deref()
                    {
                        block_device_guards_for_browser(browser.as_deref(), orig);
                    }
                }
                self.prompts.set_pending_top_url(None);
                s.url = url.clone();
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                emit_tab_meta(&self.events, self.tab_id, Some(url.clone()), None, None, None);
                emit_web_nav(&self.events, self.tab_id, frame.as_deref(), url, crate::extensions::web_nav::WebNavKind::AddressChanged);
            }
        }

        fn on_favicon_urlchange(
            &self,
            browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let (Some(browser), Some(list)) = (browser, icon_urls) else { return };
            let candidates = crate::menu::read_cef_string_list(list);
            let expected_gen = self.favicon.generation();
            let favicon = Arc::clone(&self.favicon);
            let browser = browser.clone();
            let preview = self.preview.clone();
            let snap = self.snap.clone();
            let out_tx = self.out_tx.clone();
            let _ = crate::cef_runtime::post_ui_task(move || {
                favicon.fetch_candidates(
                    &browser,
                    candidates,
                    expected_gen,
                    preview.as_ref(),
                    snap,
                    out_tx,
                );
            });
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            if let Some(title) = title {
                let mut s = self.snap.lock().unwrap();
                // Chromium's error page names itself by host alone; the failed page keeps its address's name.
                if s.load_error.as_deref().is_some_and(|e| e != "page_crashed") {
                    return;
                }
                let raw = title.to_string();
                // Never leak the internal `oc-preview://<uuid>` origin when a preview document has no <title>.
                let display = if browser_policy::preview::is_preview_scheme(&raw) {
                    s.url.clone()
                } else {
                    raw
                };
                s.title = display.clone();
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                emit_tab_meta(&self.events, self.tab_id, None, Some(display), None, None);
            }
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: NativeCursor,
            type_: CursorType,
            _custom: Option<&CursorInfo>,
        ) -> i32 {
            use sys::cef_cursor_type_t as C;
            let kind = match *type_.as_ref() {
                C::CT_HAND => CursorKind::Pointer,
                C::CT_IBEAM | C::CT_VERTICALTEXT => CursorKind::Text,
                C::CT_CROSS => CursorKind::Crosshair,
                C::CT_COLUMNRESIZE | C::CT_EASTWESTRESIZE | C::CT_EASTRESIZE | C::CT_WESTRESIZE => {
                    CursorKind::ResizeColumn
                }
                C::CT_ROWRESIZE | C::CT_NORTHSOUTHRESIZE | C::CT_NORTHRESIZE | C::CT_SOUTHRESIZE => {
                    CursorKind::ResizeRow
                }
                C::CT_GRAB => CursorKind::Grab,
                C::CT_GRABBING => CursorKind::Grabbing,
                C::CT_NOTALLOWED => CursorKind::NotAllowed,
                C::CT_MOVE => CursorKind::Move,
                _ => CursorKind::Default,
            };
            let mut s = self.snap.lock().unwrap();
            if s.cursor != kind {
                s.cursor = kind;
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
            }
            1
        }

        fn on_media_access_change(
            &self,
            _browser: Option<&mut Browser>,
            has_video_access: ::std::os::raw::c_int,
            has_audio_access: ::std::os::raw::c_int,
        ) {
            let active = has_video_access != 0 || has_audio_access != 0;
            if let Some(audible) = self.media_gate.set_capture(active) {
                let mut s = self.snap.lock().unwrap();
                if s.audible != audible {
                    s.audible = audible;
                    let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                }
            }
        }
    }
}

wrap_load_handler! {
    pub struct TabLoadHandler {
        tab_id: u64,
        file_roots: Arc<Mutex<Vec<String>>>,
        preview: Option<Arc<crate::preview::PreviewGrant>>,
        snap: Arc<Mutex<TabSnapshot>>,
        prompts: Arc<crate::prompts::TabPrompts>,
        media_gate: Arc<crate::media_gate::TabMediaGate>,
        diagnostics: Arc<crate::diagnostics::TabDiagnostics>,
        deferred_initial: Arc<AtomicBool>,
        notification_gate: Option<Arc<crate::notification_gate::TabNotificationGate>>,
        out_tx: Output,
        events: Sender<crate::Event>,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: i32,
            can_go_back: i32,
            can_go_forward: i32,
        ) {
            let loading = is_loading != 0;
            if !loading {
                self.prompts.set_pending_top_url(None);
            }
            let mut s = self.snap.lock().unwrap();
            let waiting_deferred = !loading && self.deferred_initial.load(Ordering::Acquire);
            let effective_loading = loading || waiting_deferred;
            s.loading = effective_loading;
            s.can_go_back = can_go_back != 0;
            s.can_go_forward = can_go_forward != 0;
            let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
            emit_tab_meta(&self.events, self.tab_id, None, None, Some(effective_loading), None);
        }

        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            let Some(frame) = frame else { return };
            let url = CefString::from(&frame.url()).to_string();
            emit_web_nav(&self.events, self.tab_id, Some(frame), url.clone(), crate::extensions::web_nav::WebNavKind::Committed);
            if frame.is_main() == 1 {
                if let Some(gate) = &self.notification_gate {
                    gate.on_main_load_start(&cef_frame_id(frame), &url);
                }
                self.prompts.clear_all_ext_frame_tracking();
                let (_, was_playback) = self.media_gate.reset_audible();
                let mut s = self.snap.lock().unwrap();
                s.document += 1;
                s.audible = false;
                s.playback = crate::wire::Playback::Idle;
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
                if was_playback {
                    emit_tab_meta(&self.events, self.tab_id, None, None, None, Some(false));
                }
            } else if crate::extensions::manifest::is_extension_scheme(&url) {
                self.prompts.mark_pending_ext_subframe(cef_frame_id(frame));
            }
        }

        // A document from the network (any HTTP status) replaces a failed or crashed page; Chromium's
        // own error page ends with no status.
        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, http_status_code: i32) {
            if let Some(f) = frame.as_deref() {
                let url = CefString::from(&f.url()).to_string();
                emit_web_nav(&self.events, self.tab_id, Some(f), url.clone(), crate::extensions::web_nav::WebNavKind::Completed);
                if f.is_main() != 1 {
                    if crate::extensions::manifest::is_extension_scheme(&url) {
                        self.prompts.clear_pending_ext_subframe(&cef_frame_id(f));
                    }
                    return;
                }
            }
            self.prompts.set_pending_top_url(None);
            if let Some(gate) = &self.notification_gate {
                gate.on_main_load_end();
            }
            if http_status_code <= 0 {
                return;
            }
            let mut s = self.snap.lock().unwrap();
            if s.load_error.take().is_some() {
                let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
            }
        }

        // A main-frame load that failed, as Desktop's did-fail-load: a cancelled one (a newer
        // navigation, a download) keeps the page.
        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            use sys::cef_errorcode_t as E;
            let code = *error_code.as_ref();
            let err_desc = error_text.map(CefString::to_string).unwrap_or_default();
            let fail_url = failed_url.map(CefString::to_string).unwrap_or_default();
            if code != E::ERR_ABORTED {
                emit_web_nav(
                    &self.events,
                    self.tab_id,
                    frame.as_deref(),
                    fail_url.clone(),
                    crate::extensions::web_nav::WebNavKind::ErrorOccurred { error: err_desc.clone() },
                );
            }
            if let Some(f) = frame.as_deref()
                && f.is_main() != 1
            {
                if crate::extensions::manifest::is_extension_scheme(&fail_url) {
                    self.prompts.clear_pending_ext_subframe(&cef_frame_id(f));
                }
                return;
            }
            self.prompts.set_pending_top_url(None);
            if let Some(gate) = &self.notification_gate {
                gate.on_main_load_error(code == E::ERR_ABORTED);
            }
            if code == E::ERR_ABORTED {
                return;
            }
            // Chromium blocks unsafe cross-scheme redirects (`302 -> file://` or `302 -> data:`)
            // and disallowed schemes in the network layer before `on_before_browse`: keep the
            // open page and report the policy refusal, matching Desktop's `will-redirect`.
            // Skip for a preview tab's own canceled `oc-preview://<grant>` URL (e.g. artifact 404).
            let own_preview_fail = self.preview.as_ref().is_some_and(|g| {
                !fail_url.is_empty() && g.compute_display_url(&fail_url).is_some()
            });
            if !own_preview_fail
                && matches!(code, E::ERR_UNSAFE_REDIRECT | E::ERR_DISALLOWED_URL_SCHEME | E::ERR_UNKNOWN_URL_SCHEME)
            {
                let roots = self.file_roots.lock().unwrap().clone();
                let why = if roots.is_empty() {
                    browser_policy::Refusal::Web
                } else {
                    browser_policy::Refusal::Workspace
                };
                emit_refused(&self.out_tx, self.tab_id, why);
                return;
            }
            let mut s = self.snap.lock().unwrap();
            if !fail_url.is_empty() {
                let url = self.preview.as_ref().map_or(fail_url.clone(), |g| g.sanitize_reported_url(&fail_url));
                // As Desktop's tab names a failed page: its host and port.
                let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
                s.title = rest.split(['/', '?', '#']).next().unwrap_or(rest).to_owned();
                s.url = url;
            }
            let err_code = *error_code.as_ref() as i32;
            let url_for_log = s.url.clone();
            let loading_now = s.loading;
            s.load_error = Some(if err_desc.is_empty() { format!("net error {err_code}") } else { err_desc.clone() });
            let _ = self.out_tx.send(EngineMsg::TabUpdate { tab: s.clone() });
            drop(s);
            self.diagnostics.report_load_failed(
                self.tab_id,
                err_code,
                &err_desc,
                &url_for_log,
                loading_now,
                self.prompts.agent_driven.load(Ordering::Relaxed),
                &self.out_tx,
            );
        }
    }
}
