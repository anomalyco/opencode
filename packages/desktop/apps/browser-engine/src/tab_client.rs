use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cef::rc::Rc as _;
use cef::{
    AudioHandler, AudioParameters, Browser, CefString, Client, CommandHandler, ContextMenuHandler, DialogHandler, DictionaryValue,
    DisplayHandler, DownloadHandler, FindHandler, Frame, FrameHandler, ImplBinaryValue,
    ImplAudioHandler, ImplBrowser, ImplBrowserHost, ImplClient, ImplCommandHandler, ImplDictionaryValue, ImplFrame,
    ImplFrameHandler, ImplListValue, ImplProcessMessage, JsdialogHandler, LifeSpanHandler,
    ListValue, LoadHandler, PermissionHandler, ProcessId, ProcessMessage, RenderHandler,
    RequestHandler, ValueType, WindowOpenDisposition, WrapClient, WrapCommandHandler,
    WrapAudioHandler, WrapFrameHandler, sys, wrap_audio_handler, wrap_client, wrap_command_handler, wrap_frame_handler,
};

#[derive(Clone)]
pub struct TabNativeBridge {
    pub tab_id: u64,
    pub is_preview: bool,
    pub host_clipboard: bool,
    pub context_ready: Arc<AtomicBool>,
    pub snap: Arc<Mutex<crate::wire::TabSnapshot>>,
    pub media_gate: Arc<crate::media_gate::TabMediaGate>,
    pub events: std::sync::mpsc::Sender<crate::Event>,
    pub passkeys: Arc<crate::passkeys::TabPasskeyGate>,
    pub notification_gate: Arc<crate::notification_gate::TabNotificationGate>,
    pub clipboard_gate: Arc<crate::clipboard_gate::TabClipboardGate>,
    pub host_clipboard_writes: Arc<Mutex<crate::host_clipboard::TabHostClipboardState>>,
    pub selection: Arc<Mutex<crate::selection::TabSelectionState>>,
    pub permissions: Arc<crate::permissions::PermissionTracker>,
    pub scope_id: Option<String>,
    pub out_tx: crate::output::Output,
}

/// Reads a UTF-8 string passed as a `CefBinaryValue` (or `NULL` when empty), enforcing the
/// pre-allocation O(1) byte ceiling (`max_chars * 4`) via `CefBinaryValue::size()` BEFORE
/// allocating any buffer or copying bytes out of CEF.
fn read_bounded_ipc_utf8(list: &ListValue, idx: usize, max_chars: usize) -> Option<String> {
    if idx >= list.size() {
        return None;
    }
    let ty = list.get_type(idx);
    if ty == ValueType::NULL {
        return Some(String::new());
    }
    if ty != ValueType::BINARY {
        return None;
    }
    let bin = list.binary(idx)?;
    let size = bin.size();
    if size == 0 {
        return Some(String::new());
    }
    if size > max_chars.saturating_mul(4) {
        return None;
    }
    let mut buf = vec![0u8; size];
    let read = bin.data(Some(&mut buf), 0);
    buf.truncate(read.min(size));
    let text = String::from_utf8(buf).ok()?;
    (text.chars().count() <= max_chars).then_some(text)
}

fn frame_origin(frame: &Frame) -> Option<String> {
    let mut cur = Some(frame.clone());
    for _ in 0..16 {
        let Some(f) = cur else { break };
        let url = CefString::from(&f.url()).to_string();
        if let Some(origin) = crate::prompts::origin_of(&url) {
            return Some(origin);
        }
        let lower = url.trim().to_ascii_lowercase();
        if lower != "about:blank" && lower != "about:srcdoc" && !lower.is_empty() {
            return None;
        }
        cur = f.parent();
    }
    None
}

pub(crate) fn ping_renderer_pid(frame: &Frame) {
    if frame.is_main() == 0 {
        return;
    }
    if let Some(mut msg) = cef::process_message_create(Some(&"opencode.renderer_pid_ping".into())) {
        frame.send_process_message(sys::cef_process_id_t::PID_RENDERER.into(), Some(&mut msg));
    }
}

wrap_frame_handler! {
    pub struct TabFrameHandler {
        tab_id: u64,
        prompts: Arc<crate::prompts::TabPrompts>,
        notification_gate: Option<Arc<crate::notification_gate::TabNotificationGate>>,
        events: std::sync::mpsc::Sender<crate::Event>,
    }

    impl FrameHandler {
        fn on_frame_attached(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            reattached: ::std::os::raw::c_int,
        ) {
            let Some(frame) = frame else { return };
            if frame.is_main() == 0 {
                return;
            }
            let fid = CefString::from(&frame.identifier()).to_string();
            if reattached != 0 || self.prompts.needs_frame_pid(&fid) {
                ping_renderer_pid(frame);
            }
        }

        fn on_main_frame_changed(
            &self,
            _browser: Option<&mut Browser>,
            old_frame: Option<&mut Frame>,
            new_frame: Option<&mut Frame>,
        ) {
            let old_fid = old_frame
                .as_deref()
                .map(|f| CefString::from(&f.identifier()).to_string())
                .filter(|id| !id.is_empty());
            let fid = new_frame
                .as_deref()
                .map(|f| CefString::from(&f.identifier()).to_string())
                .filter(|id| !id.is_empty());
            if let Some(gate) = &self.notification_gate {
                gate.on_main_frame_changed(old_fid.as_deref(), fid.as_deref());
            }
            if self.prompts.on_main_frame_changed(fid)
                && let Some(frame) = new_frame
            {
                ping_renderer_pid(frame);
            }
        }

        fn on_frame_destroyed(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            let Some(frame) = frame else { return };
            let fid = CefString::from(&frame.identifier()).to_string();
            self.prompts.on_frame_destroyed(&fid);
            if let Some(gate) = &self.notification_gate {
                gate.on_frame_destroyed(&fid);
            }
            if frame.is_main() == 0 {
                let _ = self.events.send(crate::Event::WebNav(crate::extensions::web_nav::WebNavSignal {
                    tab_id: self.tab_id,
                    cef_frame_id: fid,
                    parent_cef_id: None,
                    is_main: false,
                    url: String::new(),
                    kind: crate::extensions::web_nav::WebNavKind::FrameDestroyed,
                }));
            }
        }
    }
}

/// `extra_info` for a new browser:
/// - `opencode.print_gated`: locks `window.print` in the renderer before any page script (#662-B1).
/// - `opencode.host_clipboard`: routes `navigator.clipboard.writeText()` through the native V8
///   bridge to the Wayland host clipboard without arming CDP on human tabs (#70903).
pub fn browser_extra_info(print_gated: bool, host_clipboard: bool) -> Option<DictionaryValue> {
    if !print_gated && !host_clipboard {
        return None;
    }
    let dict = cef::dictionary_value_create()?;
    if print_gated {
        dict.set_bool(Some(&CefString::from("opencode.print_gated")), 1);
    }
    if host_clipboard {
        dict.set_bool(
            Some(&CefString::from(crate::host_clipboard::EXTRA_INFO_HOST_CLIPBOARD)),
            1,
        );
    }
    Some(dict)
}

/// Chrome's own browser commands a key can reach (`cef_command_ids.h`). Official's Electron has none
/// of them, so a key the pane passes to the page (Ctrl+P / S / U / O / H / J / D / T / W / R,
/// Ctrl+1..9, F1, F5, F11, F12, Ctrl+Shift+I / J / C / M, Shift+Esc) reaches the page and nothing
/// else: print (whose native dialog stops the whole engine), save page, view source, DevTools, help,
/// fullscreen, reload, open file, history, downloads, bookmark, task manager, tab and location commands.
const REFUSED_COMMANDS: [i32; 36] = [
    33002, 33007, 33009, // IDC_RELOAD, _BYPASSING_CACHE, _CLEARING_CACHE
    34014, 34015, 34016, 34017, // IDC_NEW_TAB, IDC_CLOSE_TAB, IDC_SELECT_NEXT_TAB, IDC_SELECT_PREVIOUS_TAB
    34018, 34019, 34020, 34021, 34022, 34023, 34024, 34025, 34026, // IDC_SELECT_TAB_0..7, IDC_SELECT_LAST_TAB
    34030, // IDC_FULLSCREEN
    35000, 35002, 35003, 35004, 35007, // IDC_BOOKMARK_THIS_TAB, IDC_VIEW_SOURCE, IDC_PRINT, IDC_SAVE_PAGE, IDC_BASIC_PRINT
    39001, // IDC_FOCUS_LOCATION
    40000, 40004, 40005, 40006, 40007, // IDC_OPEN_FILE, IDC_DEV_TOOLS, _CONSOLE, IDC_TASK_MANAGER, IDC_DEV_TOOLS_DEVICES
    40010, 40012, 40019, 40023, 40237, // IDC_SHOW_HISTORY, IDC_SHOW_DOWNLOADS, IDC_HELP_PAGE_VIA_KEYBOARD, IDC_DEV_TOOLS_INSPECT, _TOGGLE
    40286, 40287, 40288, // IDC_TASK_MANAGER_SHORTCUT, _CONTEXT_MENU, _MAIN_MENU
];

// Refuses `REFUSED_COMMANDS` on every tab (WS-6, #681: the pane keeps those chords with the page, as
// official does). A page's own `window.print()` is not a command: it is gated per tab kind (#662).
wrap_command_handler! {
    pub struct TabCommandHandler;

    impl CommandHandler {
        fn on_chrome_command(
            &self,
            _browser: Option<&mut Browser>,
            command_id: ::std::os::raw::c_int,
            _disposition: WindowOpenDisposition,
        ) -> ::std::os::raw::c_int {
            i32::from(REFUSED_COMMANDS.contains(&command_id))
        }
    }
}

// Chromium's own audible signal, which needs no script in the page: CEF asks for stream
// parameters each time the tab becomes audible. Answering 0 declines the capture, so the sound
// keeps playing through the speakers. This start-only signal permits a local mute control;
// only sources that also report a stop may light up session rows or the jump command.
wrap_audio_handler! {
    struct TabAudioHandler {
        snap: Arc<Mutex<crate::wire::TabSnapshot>>,
        out_tx: crate::output::Output,
    }

    impl AudioHandler {
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&mut AudioParameters>,
        ) -> ::std::os::raw::c_int {
            let mut s = self.snap.lock().unwrap();
            if s.playback == crate::wire::Playback::Idle {
                s.playback = crate::wire::Playback::Started;
                let _ = self.out_tx.send(crate::wire::EngineMsg::TabUpdate { tab: s.clone() });
            }
            0
        }
    }
}

wrap_client! {
    pub struct SidecarTabClient {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        request: RequestHandler,
        download: DownloadHandler,
        life_span: LifeSpanHandler,
        jsdialog: JsdialogHandler,
        permission: PermissionHandler,
        dialog: DialogHandler,
        find: FindHandler,
        context_menu: ContextMenuHandler,
        frame_handler: FrameHandler,
        prompts: Arc<crate::prompts::TabPrompts>,
        native_bridge: Option<TabNativeBridge>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn audio_handler(&self) -> Option<AudioHandler> {
            let bridge = self.native_bridge.as_ref()?;
            Some(TabAudioHandler::new(bridge.snap.clone(), bridge.out_tx.clone()))
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.download.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(self.jsdialog.clone())
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.permission.clone())
        }
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(self.dialog.clone())
        }
        fn find_handler(&self) -> Option<FindHandler> {
            Some(self.find.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.context_menu.clone())
        }
        fn frame_handler(&self) -> Option<FrameHandler> {
            Some(self.frame_handler.clone())
        }
        fn command_handler(&self) -> Option<CommandHandler> {
            Some(TabCommandHandler::new())
        }
        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_RENDERER) {
                return 0;
            }
            let Some(frame) = frame else { return 0 };
            let Some(msg) = message else { return 0 };
            let msg_name = msg.name();
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, "opencode.renderer_pid") {
                if frame.is_main() == 0 {
                    return 0;
                }
                if let Some(args) = msg.argument_list()
                    && args.size() > 0
                    && args.get_type(0) == ValueType::INT
                {
                    let pid = args.int(0);
                    if pid > 0 {
                        let fid = CefString::from(&frame.identifier()).to_string();
                        let main_id = browser
                            .and_then(|b| b.main_frame())
                            .map(|m| CefString::from(&m.identifier()).to_string());
                        self.prompts.record_frame_pid(fid, pid as u32, main_id.as_deref());
                    }
                }
                return 1;
            }
            let Some(bridge) = self.native_bridge.as_ref() else {
                return 0;
            };
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, crate::media_gate::PLAYBACK_MSG) {
                if frame.is_valid() != 0 && let Some(args) = msg.argument_list()
                    && args.size() == 1 && args.get_type(0) == ValueType::BOOL
                {
                    let id = CefString::from(&frame.identifier()).to_string();
                    let outcome = bridge.media_gate.frame_playback(id, args.bool(0) != 0);
                    outcome.publish(bridge.tab_id, &bridge.snap, &bridge.out_tx, &bridge.events);
                }
                return 1;
            }
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, crate::notification_gate::MSG_NOTIF) {
                // Fail closed on all iframes/subframes so a sandboxed iframe with an `https://`
                // URL can never spoof the top-level origin.
                if frame.is_main() == 0
                    || bridge.is_preview
                    || !bridge.context_ready.load(Ordering::Acquire)
                {
                    return 1;
                }
                let Some(args) = msg.argument_list() else { return 1 };
                if args.size() < 3
                    || args.get_type(0) != ValueType::INT
                    || args.get_type(1) != ValueType::INT
                    || args.get_type(2) != ValueType::INT
                {
                    return 1;
                }
                let op = args.int(0);
                if op != crate::notification_gate::NOTIF_OP_SHOW
                    && op != crate::notification_gate::NOTIF_OP_CLOSE
                {
                    return 1;
                }
                let ctx_gen = args.int(1);
                let page_id = args.int(2);
                if ctx_gen <= 0 || page_id <= 0 {
                    return 1;
                }
                let Some(b) = browser.as_deref() else { return 1 };
                let Some(main_frame) = b.main_frame() else { return 1 };
                let fid = CefString::from(&frame.identifier()).to_string();
                if fid.is_empty() || CefString::from(&main_frame.identifier()).to_string() != fid {
                    return 1;
                }
                let main_url = CefString::from(&frame.url()).to_string();
                let Some(origin) = browser_policy::destination_origin(&main_url)
                    .filter(|o| crate::prompts::is_secure_origin(o))
                else {
                    return 1;
                };
                if !bridge.notification_gate.is_committed_unsandboxed(&fid, &main_url, &origin) {
                    return 1;
                }
                let (permission_granted, title, body) = if op == crate::notification_gate::NOTIF_OP_SHOW {
                    if args.size() < 5 {
                        return 1;
                    }
                    let Some(ctx) = b
                        .host()
                        .and_then(|h| h.request_context())
                        .or_else(|| {
                            bridge.scope_id.is_none().then(cef::request_context_get_global_context).flatten()
                        })
                    else {
                        return 1;
                    };
                    let granted = bridge
                        .permissions
                        .has_notification_grant(bridge.scope_id.as_deref(), &origin)
                        && crate::permissions::is_content_setting_allowed(
                            &ctx,
                            &origin,
                            &origin,
                            crate::wire::PermissionKind::Notifications,
                        );
                    if !granted {
                        return 1;
                    }
                    let Some(title) = read_bounded_ipc_utf8(&args, 3, crate::notification_gate::MAX_TITLE) else {
                        return 1;
                    };
                    let Some(body) = read_bounded_ipc_utf8(&args, 4, crate::notification_gate::MAX_BODY) else {
                        return 1;
                    };
                    (true, title, body)
                } else {
                    (false, String::new(), String::new())
                };
                bridge.notification_gate.handle_renderer_msg(
                    bridge.tab_id,
                    fid,
                    origin,
                    op,
                    permission_granted,
                    ctx_gen,
                    page_id,
                    title,
                    body,
                    &bridge.out_tx,
                );
                return 1;
            }
            if crate::notification_gate::cef_string_eq_ascii(&msg_name, crate::passkeys::MSG_PASSKEY_REFUSED)
                && !bridge.passkeys.native()
            {
                let Some(args) = msg.argument_list() else { return 1 };
                if args.size() == 0 || args.get_type(0) != ValueType::INT {
                    return 1;
                }
                let kind = match args.int(0) {
                    crate::passkeys::PASSKEY_KIND_GET => "get".to_owned(),
                    crate::passkeys::PASSKEY_KIND_CREATE => "create".to_owned(),
                    _ => return 1,
                };
                let origin = frame_origin(frame);
                let main_frame = frame.is_main() != 0;
                let main_origin = browser_policy::destination_origin(&bridge.snap.lock().unwrap().url);
                if main_frame || (origin.is_some() && origin == main_origin) {
                    let _ = bridge.out_tx.send(crate::wire::EngineMsg::PasskeyRefused {
                        tab_id: bridge.tab_id,
                        origin,
                        main_frame,
                        kind,
                    });
                }
                return 1;
            }
            if crate::selection::handle_browser_reply(Some(frame), &msg_name, Some(msg), bridge) {
                return 1;
            }
            if crate::host_clipboard::handle_browser_msg(
                browser.as_deref(),
                frame,
                &msg_name,
                msg,
                &self.prompts,
                bridge,
            ) {
                return 1;
            }
            0
        }
    }
}
