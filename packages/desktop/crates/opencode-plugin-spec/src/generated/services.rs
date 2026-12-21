//! Static service, method, signal, and field descriptors for every contract service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

use crate::{Capability, FieldSpec, Half, MethodSpec, ParamSpec, ServiceName, ServiceSpec, SignalSpec};

/// Static contract descriptor for the `Sessions` service.
pub static SESSIONS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Sessions",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Get", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "server", ty: "string", optional: true }], ret: "Session?" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "options", ty: "SessionListOptions", optional: true }], ret: "{ Session }" },
        MethodSpec { name: "Routed", yields: false, halves: &[], params: &[], ret: "Session?" },
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[], ret: "{ Session }" },
        MethodSpec { name: "SetOwner", yields: false, halves: &[Half::Window], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "spec", ty: "SessionOwnerSpec", optional: true }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }, SignalSpec { name: "RoutedChanged", halves: &[] }],
};

/// Static contract descriptor for the `Models` service.
pub static MODELS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Models",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Get", yields: false, halves: &[], params: &[ParamSpec { name: "providerId", ty: "string", optional: false }, ParamSpec { name: "modelId", ty: "string", optional: false }], ret: "ModelInfo" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[], ret: "{ ModelEntry }" },
        MethodSpec { name: "SetBadges", yields: false, halves: &[], params: &[ParamSpec { name: "badges", ty: "{ ModelBadge }", optional: false }], ret: "()" },
        MethodSpec { name: "SetGoUsage", yields: false, halves: &[], params: &[ParamSpec { name: "go", ty: "GoUsage", optional: true }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Server` service.
pub static SERVER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Server",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "RequestAsync", yields: true, halves: &[], params: &[ParamSpec { name: "method", ty: "HttpMethod", optional: false }, ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "body", ty: "any", optional: true }, ParamSpec { name: "options", ty: "ServerRequestOptions", optional: true }], ret: "ServerResponse" },
        MethodSpec { name: "Resource", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "version", ty: "MemoVersion", optional: false }, ParamSpec { name: "items", ty: "boolean", optional: true }, ParamSpec { name: "options", ty: "ServerResourceOptions", optional: true }], ret: "Resource" },
        MethodSpec { name: "Invalidate", yields: false, halves: &[], params: &[ParamSpec { name: "prefix", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "OnEvent", yields: false, halves: &[], params: &[ParamSpec { name: "prefix", ty: "string", optional: false }, ParamSpec { name: "options", ty: "ServerEventOptions", optional: true }], ret: "Signal<ServerEvent>" },
        MethodSpec { name: "EncodeUri", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }], ret: "string" },
        MethodSpec { name: "Version", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "IsLocal", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "IsLive", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "CanWrite", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "PairAsync", yields: true, halves: &[], params: &[ParamSpec { name: "options", ty: "ServerRequestOptions", optional: true }], ret: "PairingCode?" },
        MethodSpec { name: "RpcAsync", yields: true, halves: &[], params: &[ParamSpec { name: "rpcId", ty: "string", optional: false }, ParamSpec { name: "method", ty: "string", optional: false }, ParamSpec { name: "input", ty: "any", optional: true }, ParamSpec { name: "options", ty: "ServerRequestOptions", optional: true }], ret: "ServerResponse" },
    ],
    signals: &[SignalSpec { name: "Connected", halves: &[] }],
};

/// Static contract descriptor for the `Servers` service.
pub static SERVERS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Servers",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "List", yields: false, halves: &[], params: &[], ret: "{ ServerInfo }" },
        MethodSpec { name: "Current", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "Health", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "ServerHealth?" },
        MethodSpec { name: "Connect", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Endpoint", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: true }], ret: "ServerEndpointInfo?" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Http` service.
pub static HTTP_SERVICE: ServiceSpec = ServiceSpec {
    name: "Http",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "FetchAsync", yields: true, halves: &[], params: &[ParamSpec { name: "request", ty: "HttpRequest", optional: false }], ret: "HttpResponse" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Process` service.
pub static PROCESS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Process",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Spawn", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "ProcessSpec", optional: false }], ret: "ProcessHandle" },
        MethodSpec { name: "RunAsync", yields: true, halves: &[], params: &[ParamSpec { name: "spec", ty: "ProcessSpec", optional: false }], ret: "ProcessOutput" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Store` service.
pub static STORE_SERVICE: ServiceSpec = ServiceSpec {
    name: "Store",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Value", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "default", ty: "T", optional: false }], ret: "StoreValue<T>" },
        MethodSpec { name: "SessionValue", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "default", ty: "T", optional: false }], ret: "SessionStoreValue<T>" },
        MethodSpec { name: "Memory", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "initial", ty: "T", optional: false }], ret: "StoreValue<T>" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Contracts` service.
pub static CONTRACTS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Contracts",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Provide", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "value", ty: "any", optional: false }], ret: "Contribution" },
        MethodSpec { name: "Use", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "Live<any>" },
        MethodSpec { name: "Summary", yields: false, halves: &[], params: &[], ret: "{ [string]: LiveState }" },
        MethodSpec { name: "Register", yields: false, halves: &[], params: &[ParamSpec { name: "registryId", ty: "string", optional: false }, ParamSpec { name: "item", ty: "any", optional: false }], ret: "Contribution" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "registryId", ty: "string", optional: false }], ret: "{ any }" },
        MethodSpec { name: "RegistryChanged", yields: false, halves: &[], params: &[ParamSpec { name: "registryId", ty: "string", optional: false }], ret: "Signal<string>" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Console` service.
pub static CONSOLE_SERVICE: ServiceSpec = ServiceSpec {
    name: "Console",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Log", yields: false, halves: &[], params: &[ParamSpec { name: "", ty: "...any", optional: false }], ret: "()" },
        MethodSpec { name: "Warn", yields: false, halves: &[], params: &[ParamSpec { name: "", ty: "...any", optional: false }], ret: "()" },
        MethodSpec { name: "Error", yields: false, halves: &[], params: &[ParamSpec { name: "", ty: "...any", optional: false }], ret: "()" },
        MethodSpec { name: "Lines", yields: false, halves: &[], params: &[], ret: "{ ConsoleLine }" },
        MethodSpec { name: "Clear", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "Eval", yields: false, halves: &[], params: &[ParamSpec { name: "pluginId", ty: "string", optional: false }, ParamSpec { name: "source", ty: "string", optional: false }], ret: "ConsoleEvalResult" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Toast` service.
pub static TOAST_SERVICE: ServiceSpec = ServiceSpec {
    name: "Toast",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Show", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "ToastSpec", optional: false }], ret: "ToastHandle" },
        MethodSpec { name: "Info", yields: false, halves: &[], params: &[ParamSpec { name: "title", ty: "string", optional: false }, ParamSpec { name: "description", ty: "string", optional: true }], ret: "ToastHandle" },
        MethodSpec { name: "Success", yields: false, halves: &[], params: &[ParamSpec { name: "title", ty: "string", optional: false }, ParamSpec { name: "description", ty: "string", optional: true }], ret: "ToastHandle" },
        MethodSpec { name: "Error", yields: false, halves: &[], params: &[ParamSpec { name: "title", ty: "string", optional: false }, ParamSpec { name: "description", ty: "string", optional: true }], ret: "ToastHandle" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Popover` service.
pub static POPOVER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Popover",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "PopoverOpenSpec", optional: false }], ret: "()" },
        MethodSpec { name: "Toggle", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "PopoverOpenSpec", optional: false }], ret: "()" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "IsOpen", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Dialog` service.
pub static DIALOG_SERVICE: ServiceSpec = ServiceSpec {
    name: "Dialog",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "data", ty: "{ [string]: any }", optional: true }], ret: "()" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "IsOpen", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "AnyOpen", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "ConfirmAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "DialogConfirmSpec", optional: false }], ret: "boolean" },
        MethodSpec { name: "AlertAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "DialogAlertSpec", optional: false }], ret: "()" },
        MethodSpec { name: "PromptAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "DialogPromptSpec", optional: false }], ret: "string?" },
        MethodSpec { name: "SelectAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "DialogSelectSpec", optional: false }], ret: "string?" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Tabs` service.
pub static TABS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Tabs",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "List", yields: false, halves: &[], params: &[], ret: "{ TabInfo }" },
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "TabOpenSpec", optional: true }], ret: "string?" },
        MethodSpec { name: "Focus", yields: false, halves: &[], params: &[ParamSpec { name: "tabId", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[ParamSpec { name: "tabId", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Move", yields: false, halves: &[], params: &[ParamSpec { name: "tabId", ty: "string", optional: false }, ParamSpec { name: "index", ty: "integer", optional: false }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Menu` service.
pub static MENU_SERVICE: ServiceSpec = ServiceSpec {
    name: "Menu",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "OpenAsync", yields: true, halves: &[], params: &[ParamSpec { name: "spec", ty: "MenuOpenSpec", optional: false }], ret: "string?" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Layout` service.
pub static LAYOUT_SERVICE: ServiceSpec = ServiceSpec {
    name: "Layout",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "OpenPanel", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "options", ty: "OpenPanelOptions", optional: true }], ret: "()" },
        MethodSpec { name: "TogglePanel", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "options", ty: "OpenPanelOptions", optional: true }], ret: "()" },
        MethodSpec { name: "ClosePanel", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "options", ty: "OpenPanelOptions", optional: true }], ret: "()" },
        MethodSpec { name: "HidePanel", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "options", ty: "OpenPanelOptions", optional: true }], ret: "()" },
        MethodSpec { name: "PanelState", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "PanelState" },
        MethodSpec { name: "SideWidth", yields: false, halves: &[], params: &[], ret: "number" },
        MethodSpec { name: "ResizeSide", yields: false, halves: &[], params: &[ParamSpec { name: "width", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "SetPanelCompact", yields: false, halves: &[], params: &[ParamSpec { name: "panelId", ty: "string", optional: false }, ParamSpec { name: "compact", ty: "boolean", optional: false }], ret: "()" },
        MethodSpec { name: "StoredPanels", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "{ string }" },
        MethodSpec { name: "ScrollGet", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "number?" },
        MethodSpec { name: "ScrollSet", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }, ParamSpec { name: "offset", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "OpenSettings", yields: false, halves: &[], params: &[ParamSpec { name: "pageId", ty: "string", optional: true }], ret: "()" },
        MethodSpec { name: "NewDraft", yields: false, halves: &[], params: &[ParamSpec { name: "directory", ty: "string", optional: false }, ParamSpec { name: "prompt", ty: "string", optional: true }], ret: "()" },
        MethodSpec { name: "OpenDraft", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "DraftSpec", optional: false }], ret: "()" },
        MethodSpec { name: "OpenProject", yields: false, halves: &[], params: &[ParamSpec { name: "serverKey", ty: "string", optional: false }, ParamSpec { name: "title", ty: "string", optional: true }], ret: "()" },
        MethodSpec { name: "Narrow", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "PanelSidebar", yields: false, halves: &[], params: &[], ret: "PanelSidebarInfo" },
        MethodSpec { name: "TogglePanelSidebar", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "MovePanelSidebar", yields: false, halves: &[], params: &[ParamSpec { name: "side", ty: "PanelSidebarSide", optional: false }], ret: "()" },
        MethodSpec { name: "OpenDrawerView", yields: false, halves: &[], params: &[ParamSpec { name: "title", ty: "string", optional: false }, ParamSpec { name: "data", ty: "{ [string]: any }", optional: true }], ret: "()" },
        MethodSpec { name: "RegionOpen", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "boolean" },
        MethodSpec { name: "RegionFocused", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Focus", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "()" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Links` service.
pub static LINKS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Links",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "link", ty: "Link", optional: false }], ret: "boolean" },
        MethodSpec { name: "Exists", yields: false, halves: &[], params: &[ParamSpec { name: "link", ty: "Link", optional: false }], ret: "boolean" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Commands` service.
pub static COMMANDS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Commands",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Run", yields: false, halves: &[], params: &[ParamSpec { name: "commandId", ty: "string", optional: false }, ParamSpec { name: "input", ty: "string", optional: true }], ret: "boolean" },
        MethodSpec { name: "Keybind", yields: false, halves: &[], params: &[ParamSpec { name: "commandId", ty: "string", optional: false }], ret: "string?" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Theme` service.
pub static THEME_SERVICE: ServiceSpec = ServiceSpec {
    name: "Theme",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Current", yields: false, halves: &[], params: &[], ret: "ThemeInfo" },
        MethodSpec { name: "IsDark", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Resolve", yields: false, halves: &[], params: &[ParamSpec { name: "color", ty: "Color", optional: false }], ret: "string" },
        MethodSpec { name: "Font", yields: false, halves: &[], params: &[ParamSpec { name: "family", ty: "FontFamily", optional: false }], ret: "string" },
        MethodSpec { name: "Scheme", yields: false, halves: &[], params: &[], ret: "ThemeScheme" },
        MethodSpec { name: "SetScheme", yields: false, halves: &[Half::Window], params: &[ParamSpec { name: "scheme", ty: "ThemeScheme", optional: false }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `App` service.
pub static APP_SERVICE: ServiceSpec = ServiceSpec {
    name: "App",
    halves: &[Half::Window, Half::App],
    fields: &[FieldSpec { name: "Version", ty: "string" }, FieldSpec { name: "Channel", ty: "Channel" }, FieldSpec { name: "Platform", ty: "Platform" }, FieldSpec { name: "Commit", ty: "string?" }, FieldSpec { name: "BetaNotes", ty: "any?" }],
    methods: &[
        MethodSpec { name: "Locale", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "Arg", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }], ret: "string?" },
        MethodSpec { name: "LogsDir", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "DownloadsDir", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "ReducedMotion", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Announce", yields: false, halves: &[], params: &[ParamSpec { name: "message", ty: "string", optional: false }, ParamSpec { name: "politeness", ty: "AnnouncePoliteness", optional: true }], ret: "()" },
        MethodSpec { name: "CliCommand", yields: false, halves: &[], params: &[], ret: "CliCommand?" },
        MethodSpec { name: "HostWindowCount", yields: false, halves: &[], params: &[], ret: "integer" },
        MethodSpec { name: "PluginOptions", yields: false, halves: &[], params: &[], ret: "{ [string]: any }" },
        MethodSpec { name: "PluginDataDir", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "TempDir", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "ReadDataFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: false }, ParamSpec { name: "options", ty: "DataFileOptions", optional: true }], ret: "string?" },
        MethodSpec { name: "ReadDataBytesAsync", yields: true, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: false }, ParamSpec { name: "options", ty: "DataFileOptions", optional: true }], ret: "buffer?" },
        MethodSpec { name: "WriteDataFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: false }, ParamSpec { name: "content", ty: "string | buffer", optional: false }, ParamSpec { name: "options", ty: "DataFileOptions", optional: true }], ret: "WriteFileResult" },
        MethodSpec { name: "ListDataDirAsync", yields: true, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: true }, ParamSpec { name: "options", ty: "DataFileOptions", optional: true }], ret: "{ DirEntry }?" },
        MethodSpec { name: "DeleteDataFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: false }, ParamSpec { name: "options", ty: "DataFileOptions", optional: true }], ret: "boolean" },
        MethodSpec { name: "SetBadge", yields: false, halves: &[], params: &[ParamSpec { name: "count", ty: "integer", optional: true }], ret: "()" },
        MethodSpec { name: "Route", yields: false, halves: &[Half::Window], params: &[], ret: "RouteInfo" },
    ],
    signals: &[SignalSpec { name: "LocaleChanged", halves: &[] }, SignalSpec { name: "ReducedMotionChanged", halves: &[] }, SignalSpec { name: "BeforeQuit", halves: &[Half::App] }, SignalSpec { name: "HostWindowClosed", halves: &[] }, SignalSpec { name: "RouteChanged", halves: &[Half::Window] }, SignalSpec { name: "VisibilityChanged", halves: &[Half::Window] }],
};

/// Static contract descriptor for the `System` service.
pub static SYSTEM_SERVICE: ServiceSpec = ServiceSpec {
    name: "System",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "CopyText", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "ClipboardImageAsync", yields: true, halves: &[Half::Window], params: &[], ret: "ClipboardImageResult?" },
        MethodSpec { name: "ClipboardTextAsync", yields: true, halves: &[Half::Window], params: &[], ret: "string?" },
        MethodSpec { name: "OpenExternal", yields: false, halves: &[], params: &[ParamSpec { name: "url", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Reveal", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Now", yields: false, halves: &[], params: &[], ret: "number" },
        MethodSpec { name: "UtcOffset", yields: false, halves: &[], params: &[ParamSpec { name: "ms", ty: "number", optional: false }], ret: "number" },
        MethodSpec { name: "FreePort", yields: false, halves: &[], params: &[], ret: "number?" },
        MethodSpec { name: "RandomId", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "OpenPath", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "boolean" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Notifications` service.
pub static NOTIFICATIONS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Notifications",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Notify", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "NotificationSpec", optional: false }], ret: "()" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Workspace` service.
pub static WORKSPACE_SERVICE: ServiceSpec = ServiceSpec {
    name: "Workspace",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "ReadFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "ReadResult" },
        MethodSpec { name: "SaveDownloadAsync", yields: true, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "content", ty: "string", optional: false }], ret: "SaveResult" },
        MethodSpec { name: "OpenDocument", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "CodeDocument" },
        MethodSpec { name: "OpenTree", yields: false, halves: &[], params: &[ParamSpec { name: "directory", ty: "string", optional: false }], ret: "FileTreeModel" },
        MethodSpec { name: "OpenInApps", yields: false, halves: &[], params: &[], ret: "{ OpenInApp }" },
        MethodSpec { name: "OpenIn", yields: false, halves: &[], params: &[ParamSpec { name: "appId", ty: "string", optional: false }, ParamSpec { name: "path", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Relative", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "directory", ty: "string", optional: false }], ret: "string?" },
        MethodSpec { name: "OpenFile", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "options", ty: "OpenFileOptions", optional: true }], ret: "()" },
        MethodSpec { name: "WriteFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "content", ty: "string | buffer", optional: false }, ParamSpec { name: "opts", ty: "WriteFileOptions", optional: true }], ret: "WriteFileResult" },
        MethodSpec { name: "ListDirAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: true }], ret: "{ DirEntry }" },
        MethodSpec { name: "StatAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "StatResult" },
        MethodSpec { name: "SearchFilesAsync", yields: true, halves: &[], params: &[ParamSpec { name: "query", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "SearchFilesOptions", optional: true }], ret: "{ string }" },
        MethodSpec { name: "PickFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "PickFileOptions", optional: true }], ret: "{ string }?" },
        MethodSpec { name: "PickDirectoryAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "PickDirectoryOptions", optional: true }], ret: "string?" },
        MethodSpec { name: "WatchPath", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "WatchHandle" },
        MethodSpec { name: "CreateDirAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "CreateDirOptions", optional: true }], ret: "WriteFileResult" },
        MethodSpec { name: "DeleteFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "DeleteFileOptions", optional: true }], ret: "WriteFileResult" },
        MethodSpec { name: "RenameFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "from", ty: "string", optional: false }, ParamSpec { name: "to", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "RenameFileOptions", optional: true }], ret: "WriteFileResult" },
        MethodSpec { name: "ReadBytesAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }], ret: "buffer?" },
        MethodSpec { name: "SaveFileAsAsync", yields: true, halves: &[Half::Window], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "content", ty: "string | buffer", optional: false }], ret: "boolean" },
    ],
    signals: &[SignalSpec { name: "FileChanged", halves: &[] }, SignalSpec { name: "Removed", halves: &[] }],
};

/// Static contract descriptor for the `Diff` service.
pub static DIFF_SERVICE: ServiceSpec = ServiceSpec {
    name: "Diff",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "DiffOpenSpec", optional: false }], ret: "DiffDocument" },
        MethodSpec { name: "Mode", yields: false, halves: &[], params: &[], ret: "DiffMode" },
        MethodSpec { name: "SetMode", yields: false, halves: &[], params: &[ParamSpec { name: "mode", ty: "DiffMode", optional: false }], ret: "()" },
        MethodSpec { name: "Summary", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "DiffSummary" },
        MethodSpec { name: "Files", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "{ DiffFile }" },
        MethodSpec { name: "FromFiles", yields: false, halves: &[], params: &[ParamSpec { name: "files", ty: "{ CustomDiffFile }", optional: false }], ret: "DiffDocument" },
        MethodSpec { name: "FromPatch", yields: false, halves: &[], params: &[ParamSpec { name: "patch", ty: "string", optional: false }], ret: "DiffDocument" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Terminal` service.
pub static TERMINAL_SERVICE: ServiceSpec = ServiceSpec {
    name: "Terminal",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Create", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "TerminalSpec", optional: false }], ret: "PtySession" },
        MethodSpec { name: "Attach", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "PtySession?" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "open", ty: "{ string }", optional: true }], ret: "{ TerminalInfo }" },
        MethodSpec { name: "Available", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "New", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "()" },
        MethodSpec { name: "Toggle", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "Select", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "focus", ty: "boolean", optional: false }], ret: "()" },
        MethodSpec { name: "OpenAsync", yields: true, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "newTerminal", ty: "boolean", optional: true }], ret: "TerminalOpened" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Browser` service.
pub static BROWSER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Browser",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "OpenAsync", yields: true, halves: &[], params: &[ParamSpec { name: "spec", ty: "BrowserOpenSpec", optional: false }], ret: "BrowserTab?" },
        MethodSpec { name: "Tabs", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "{ BrowserTab }" },
        MethodSpec { name: "Get", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "BrowserTab?" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "open", ty: "{ string }", optional: true }], ret: "{ BrowserTabInfo }" },
        MethodSpec { name: "Active", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }], ret: "BrowserTab?" },
        MethodSpec { name: "Selected", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "BrowserTab?" },
        MethodSpec { name: "Focused", yields: false, halves: &[], params: &[], ret: "BrowserTab?" },
        MethodSpec { name: "Available", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Engine", yields: false, halves: &[], params: &[], ret: "BrowserEngine" },
        MethodSpec { name: "NormalizeUrl", yields: false, halves: &[], params: &[ParamSpec { name: "url", ty: "string", optional: false }, ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "string" },
        MethodSpec { name: "Prepare", yields: false, halves: &[], params: &[ParamSpec { name: "seconds", ty: "number", optional: true }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }, SignalSpec { name: "Picked", halves: &[] }],
};

/// Static contract descriptor for the `Composer` service.
pub static COMPOSER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Composer",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "InsertPill", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "label", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Active", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Directory", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "Model", yields: false, halves: &[], params: &[], ret: "ComposerModel?" },
        MethodSpec { name: "Picker", yields: false, halves: &[], params: &[], ret: "ComposerPicker?" },
        MethodSpec { name: "Text", yields: false, halves: &[], params: &[], ret: "string" },
        MethodSpec { name: "SetText", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "InsertText", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Focus", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "SetModel", yields: false, halves: &[], params: &[ParamSpec { name: "providerId", ty: "string", optional: false }, ParamSpec { name: "modelId", ty: "string", optional: false }, ParamSpec { name: "variant", ty: "string", optional: true }], ret: "()" },
        MethodSpec { name: "Quotable", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "AttachQuote", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "ComposerQuoteSpec", optional: false }], ret: "()" },
        MethodSpec { name: "SetGhostText", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: true }, ParamSpec { name: "opts", ty: "GhostTextOptions", optional: true }], ret: "()" },
        MethodSpec { name: "ClearGhostText", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "Focused", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Composing", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "SetVariant", yields: false, halves: &[], params: &[ParamSpec { name: "variant", ty: "string", optional: true }], ret: "boolean" },
        MethodSpec { name: "Delivery", yields: false, halves: &[], params: &[], ret: "ComposerDelivery?" },
        MethodSpec { name: "AttachFile", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "ComposerFileAttachmentSpec", optional: false }], ret: "string?" },
        MethodSpec { name: "AttachNote", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "ComposerNoteAttachmentSpec", optional: false }], ret: "string?" },
        MethodSpec { name: "UpdateAttachment", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "patch", ty: "ComposerAttachmentPatch", optional: false }], ret: "boolean" },
        MethodSpec { name: "DetachAttachment", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "SendAttachment", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "IsEmpty", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "Agent", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "SetAgent", yields: false, halves: &[], params: &[ParamSpec { name: "agent", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "AutoAccept", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "SetAutoAccept", yields: false, halves: &[], params: &[ParamSpec { name: "on", ty: "boolean", optional: false }], ret: "boolean" },
        MethodSpec { name: "Selection", yields: false, halves: &[], params: &[], ret: "EditorSelection" },
        MethodSpec { name: "SetSelection", yields: false, halves: &[], params: &[ParamSpec { name: "anchor", ty: "integer", optional: false }, ParamSpec { name: "focus", ty: "integer", optional: false }], ret: "boolean" },
        MethodSpec { name: "RevealCaret", yields: false, halves: &[], params: &[], ret: "()" },
    ],
    signals: &[SignalSpec { name: "PickerChanged", halves: &[] }, SignalSpec { name: "TextChanged", halves: &[] }, SignalSpec { name: "FocusChanged", halves: &[] }, SignalSpec { name: "Submitted", halves: &[] }],
};

/// Static contract descriptor for the `Office` service.
pub static OFFICE_SERVICE: ServiceSpec = ServiceSpec {
    name: "Office",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "OpenAsync", yields: true, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "directory", ty: "string", optional: false }, ParamSpec { name: "kind", ty: "OfficeKind", optional: false }], ret: "OfficeFile" },
        MethodSpec { name: "Version", yields: false, halves: &[], params: &[ParamSpec { name: "document", ty: "OfficeDocument", optional: false }], ret: "number" },
        MethodSpec { name: "SetSheet", yields: false, halves: &[], params: &[ParamSpec { name: "document", ty: "OfficeDocument", optional: false }, ParamSpec { name: "index", ty: "integer", optional: false }], ret: "()" },
        MethodSpec { name: "Sheet", yields: false, halves: &[], params: &[ParamSpec { name: "document", ty: "OfficeDocument", optional: false }], ret: "integer" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[ParamSpec { name: "document", ty: "OfficeDocument", optional: false }], ret: "()" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Updater` service.
pub static UPDATER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Updater",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "State", yields: false, halves: &[], params: &[], ret: "UpdaterState?" },
        MethodSpec { name: "CheckAsync", yields: true, halves: &[], params: &[], ret: "UpdaterState" },
        MethodSpec { name: "InstallAsync", yields: true, halves: &[], params: &[], ret: "string?" },
    ],
    signals: &[SignalSpec { name: "StateChanged", halves: &[] }],
};

/// Static contract descriptor for the `Diagnostics` service.
pub static DIAGNOSTICS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Diagnostics",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Memory", yields: false, halves: &[], params: &[], ret: "{ [string]: any }?" },
        MethodSpec { name: "Metrics", yields: false, halves: &[], params: &[ParamSpec { name: "pluginId", ty: "string", optional: true }], ret: "PluginMetrics?" },
        MethodSpec { name: "Plugins", yields: false, halves: &[], params: &[], ret: "{ string }" },
        MethodSpec { name: "Get", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }], ret: "any" },
        MethodSpec { name: "Set", yields: false, halves: &[], params: &[ParamSpec { name: "name", ty: "string", optional: false }, ParamSpec { name: "value", ty: "any", optional: false }], ret: "()" },
        MethodSpec { name: "HeapSnapshotAsync", yields: true, halves: &[], params: &[], ret: "SaveResult" },
        MethodSpec { name: "Perf", yields: false, halves: &[], params: &[], ret: "PerfSnapshot?" },
        MethodSpec { name: "PerfControl", yields: false, halves: &[], params: &[ParamSpec { name: "action", ty: "PerfAction", optional: false }, ParamSpec { name: "arg", ty: "PerfCapture", optional: true }], ret: "PerfControlResult" },
        MethodSpec { name: "PerfSummary", yields: false, halves: &[], params: &[], ret: "PerfSummary?" },
        MethodSpec { name: "PerfExportAsync", yields: true, halves: &[], params: &[], ret: "SaveResult" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Power` service.
pub static POWER_SERVICE: ServiceSpec = ServiceSpec {
    name: "Power",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "KeepAwake", yields: false, halves: &[], params: &[ParamSpec { name: "reason", ty: "string", optional: true }], ret: "PowerLock" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Qr` service.
pub static QR_SERVICE: ServiceSpec = ServiceSpec {
    name: "Qr",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Encode", yields: false, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }], ret: "QrCode" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Askpass` service.
pub static ASKPASS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Askpass",
    halves: &[Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Listen", yields: false, halves: &[], params: &[], ret: "AskpassListener" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Images` service.
pub static IMAGES_SERVICE: ServiceSpec = ServiceSpec {
    name: "Images",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Load", yields: false, halves: &[], params: &[ParamSpec { name: "src", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "ImageLoadOptions", optional: true }], ret: "ImageId" },
        MethodSpec { name: "LoadWorkspace", yields: false, halves: &[], params: &[ParamSpec { name: "path", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "ImageLoadOptions", optional: true }], ret: "ImageId?" },
        MethodSpec { name: "State", yields: false, halves: &[], params: &[ParamSpec { name: "image", ty: "ImageId", optional: false }], ret: "ImageState" },
        MethodSpec { name: "VideoFailed", yields: false, halves: &[], params: &[ParamSpec { name: "src", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "FromEncoded", yields: false, halves: &[], params: &[ParamSpec { name: "data", ty: "buffer | string", optional: false }], ret: "ImageId?" },
        MethodSpec { name: "FromSvg", yields: false, halves: &[], params: &[ParamSpec { name: "svg", ty: "string", optional: false }], ret: "ImageId?" },
        MethodSpec { name: "FromRgba", yields: false, halves: &[], params: &[ParamSpec { name: "pixels", ty: "buffer | string", optional: false }, ParamSpec { name: "width", ty: "number", optional: false }, ParamSpec { name: "height", ty: "number", optional: false }], ret: "ImageId?" },
        MethodSpec { name: "CreateSurface", yields: false, halves: &[], params: &[ParamSpec { name: "width", ty: "integer", optional: false }, ParamSpec { name: "height", ty: "integer", optional: false }], ret: "ImageId?" },
        MethodSpec { name: "UpdateRgba", yields: false, halves: &[], params: &[ParamSpec { name: "image", ty: "ImageId", optional: false }, ParamSpec { name: "pixels", ty: "buffer | string", optional: false }, ParamSpec { name: "width", ty: "integer", optional: false }, ParamSpec { name: "height", ty: "integer", optional: false }], ret: "boolean" },
        MethodSpec { name: "UpdateRgbaRect", yields: false, halves: &[], params: &[ParamSpec { name: "image", ty: "ImageId", optional: false }, ParamSpec { name: "x", ty: "integer", optional: false }, ParamSpec { name: "y", ty: "integer", optional: false }, ParamSpec { name: "width", ty: "integer", optional: false }, ParamSpec { name: "height", ty: "integer", optional: false }, ParamSpec { name: "bytes", ty: "buffer | string", optional: false }], ret: "boolean" },
        MethodSpec { name: "UpdateEncodedAsync", yields: true, halves: &[], params: &[ParamSpec { name: "image", ty: "ImageId", optional: false }, ParamSpec { name: "bytes", ty: "buffer | string", optional: false }], ret: "boolean" },
        MethodSpec { name: "Release", yields: false, halves: &[], params: &[ParamSpec { name: "image", ty: "ImageId", optional: false }], ret: "()" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Video` service.
pub static VIDEO_SERVICE: ServiceSpec = ServiceSpec {
    name: "Video",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "src", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "VideoOpenOptions", optional: true }], ret: "VideoId?" },
        MethodSpec { name: "Play", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }], ret: "()" },
        MethodSpec { name: "Pause", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }], ret: "()" },
        MethodSpec { name: "Seek", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }, ParamSpec { name: "seconds", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "SetRate", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }, ParamSpec { name: "rate", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "SetMuted", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }, ParamSpec { name: "muted", ty: "boolean", optional: false }], ret: "()" },
        MethodSpec { name: "SetVolume", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }, ParamSpec { name: "volume", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "SetLoop", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }, ParamSpec { name: "looping", ty: "boolean", optional: false }], ret: "()" },
        MethodSpec { name: "State", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }], ret: "VideoState" },
        MethodSpec { name: "Release", yields: false, halves: &[], params: &[ParamSpec { name: "video", ty: "VideoId", optional: false }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Audio` service.
pub static AUDIO_SERVICE: ServiceSpec = ServiceSpec {
    name: "Audio",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "SpeakAsync", yields: true, halves: &[], params: &[ParamSpec { name: "text", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "AudioSpeakOptions", optional: true }], ret: "boolean" },
        MethodSpec { name: "StopSpeaking", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "VoicesAsync", yields: true, halves: &[], params: &[], ret: "{ AudioVoice }" },
        MethodSpec { name: "PlayFileAsync", yields: true, halves: &[], params: &[ParamSpec { name: "src", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "AudioPlayOptions", optional: true }], ret: "boolean" },
        MethodSpec { name: "PlayBytesAsync", yields: true, halves: &[], params: &[ParamSpec { name: "bytes", ty: "buffer | string", optional: false }, ParamSpec { name: "mime", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "AudioPlayOptions", optional: true }], ret: "boolean" },
        MethodSpec { name: "Pause", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "Resume", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "Stop", yields: false, halves: &[], params: &[], ret: "()" },
        MethodSpec { name: "SetVolume", yields: false, halves: &[], params: &[ParamSpec { name: "volume", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "Position", yields: false, halves: &[], params: &[], ret: "AudioPosition?" },
        MethodSpec { name: "Seek", yields: false, halves: &[], params: &[ParamSpec { name: "seconds", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "SetRate", yields: false, halves: &[], params: &[ParamSpec { name: "rate", ty: "number", optional: false }], ret: "()" },
        MethodSpec { name: "ListInputDevicesAsync", yields: true, halves: &[], params: &[], ret: "{ AudioInputDevice }" },
        MethodSpec { name: "StartCaptureAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "AudioCaptureOptions", optional: true }], ret: "AudioCaptureHandle?" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `I18n` service.
pub static I18N_SERVICE: ServiceSpec = ServiceSpec {
    name: "I18n",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "T", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }, ParamSpec { name: "args", ty: "{ [string]: any }", optional: true }], ret: "string" },
        MethodSpec { name: "Has", yields: false, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "Locale", yields: false, halves: &[], params: &[], ret: "LocaleInfo" },
        MethodSpec { name: "Direction", yields: false, halves: &[], params: &[], ret: "TextDirection" },
        MethodSpec { name: "Plural", yields: false, halves: &[], params: &[ParamSpec { name: "count", ty: "number", optional: false }], ret: "PluralCategory" },
        MethodSpec { name: "Number", yields: false, halves: &[], params: &[ParamSpec { name: "value", ty: "number", optional: false }, ParamSpec { name: "format", ty: "NumberFormat", optional: true }], ret: "string" },
        MethodSpec { name: "Date", yields: false, halves: &[], params: &[ParamSpec { name: "ms", ty: "number", optional: false }, ParamSpec { name: "style", ty: "DateStyle", optional: false }], ret: "string" },
        MethodSpec { name: "RelativeTime", yields: false, halves: &[], params: &[ParamSpec { name: "value", ty: "number", optional: false }, ParamSpec { name: "unit", ty: "TimeUnit", optional: false }], ret: "string" },
        MethodSpec { name: "RelativeDay", yields: false, halves: &[], params: &[ParamSpec { name: "days", ty: "number", optional: false }], ret: "string?" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "items", ty: "{ string }", optional: false }], ret: "string" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `WebSocket` service.
pub static WEB_SOCKET_SERVICE: ServiceSpec = ServiceSpec {
    name: "WebSocket",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Connect", yields: false, halves: &[], params: &[ParamSpec { name: "url", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "WsConnectOptions", optional: true }], ret: "WebSocketHandle" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Plugins` service.
pub static PLUGINS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Plugins",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "ListAsync", yields: true, halves: &[], params: &[ParamSpec { name: "dir", ty: "string", optional: true }], ret: "{ ServerPluginInfo }" },
        MethodSpec { name: "CheckUpdatesAsync", yields: true, halves: &[], params: &[ParamSpec { name: "target", ty: "string", optional: true }], ret: "{ ServerPluginInfo }" },
        MethodSpec { name: "UpdateAsync", yields: true, halves: &[], params: &[ParamSpec { name: "targets", ty: "{ string }", optional: false }], ret: "boolean" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Embeds` service.
pub static EMBEDS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Embeds",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Available", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "CreateAsync", yields: true, halves: &[], params: &[ParamSpec { name: "opts", ty: "EmbedCreateOptions", optional: true }], ret: "string" },
        MethodSpec { name: "Navigate", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "url", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Reload", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Back", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Forward", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "State", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "EmbedState" },
        MethodSpec { name: "EvalAsync", yields: true, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "js", ty: "string", optional: false }], ret: "any" },
        MethodSpec { name: "InsertCss", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "css", ty: "string", optional: false }], ret: "string?" },
        MethodSpec { name: "RemoveCss", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "cssKey", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "PostMessage", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "payload", ty: "any", optional: false }], ret: "boolean" },
        MethodSpec { name: "CaptureAsync", yields: true, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "ImageId?" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }, SignalSpec { name: "Message", halves: &[] }],
};

/// Static contract descriptor for the `Windows` service.
pub static WINDOWS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Windows",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Open", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "WindowOpenOptions", optional: true }], ret: "()" },
        MethodSpec { name: "Close", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "IsOpen", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "SetTitle", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "title", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "SetAlwaysOnTop", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "alwaysOnTop", ty: "boolean", optional: false }], ret: "()" },
        MethodSpec { name: "Focus", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "()" },
        MethodSpec { name: "List", yields: false, halves: &[], params: &[], ret: "{ WindowInfo }" },
        MethodSpec { name: "Displays", yields: false, halves: &[], params: &[], ret: "{ DisplayInfo }" },
        MethodSpec { name: "ParentBounds", yields: false, halves: &[], params: &[], ret: "WindowBounds?" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Timeline` service.
pub static TIMELINE_SERVICE: ServiceSpec = ServiceSpec {
    name: "Timeline",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Turns", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: true }], ret: "{ TurnSummary }" },
        MethodSpec { name: "ActiveMessage", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "ScrollToMessage", yields: false, halves: &[], params: &[ParamSpec { name: "sessionId", ty: "string", optional: false }, ParamSpec { name: "messageId", ty: "string", optional: false }, ParamSpec { name: "opts", ty: "TimelineScrollOptions", optional: true }], ret: "boolean" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }, SignalSpec { name: "ActiveMessageChanged", halves: &[] }],
};

/// Static contract descriptor for the `Comments` service.
pub static COMMENTS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Comments",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "List", yields: false, halves: &[], params: &[ParamSpec { name: "file", ty: "string", optional: true }], ret: "{ DraftComment }" },
        MethodSpec { name: "Add", yields: false, halves: &[], params: &[ParamSpec { name: "spec", ty: "DraftCommentSpec", optional: false }], ret: "string?" },
        MethodSpec { name: "Update", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "comment", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "Remove", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "Focused", yields: false, halves: &[], params: &[], ret: "string?" },
        MethodSpec { name: "SetFocused", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: true }], ret: "()" },
    ],
    signals: &[SignalSpec { name: "Changed", halves: &[] }],
};

/// Static contract descriptor for the `Shaders` service.
pub static SHADERS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Shaders",
    halves: &[Half::Window],
    fields: &[],
    methods: &[
        MethodSpec { name: "Create", yields: false, halves: &[], params: &[ParamSpec { name: "source", ty: "string", optional: false }, ParamSpec { name: "entryPoint", ty: "string", optional: true }], ret: "string?" },
        MethodSpec { name: "Load", yields: false, halves: &[], params: &[ParamSpec { name: "relPath", ty: "string", optional: false }, ParamSpec { name: "entryPoint", ty: "string", optional: true }], ret: "string?" },
        MethodSpec { name: "Release", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "Status", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "ShaderStatus" },
        MethodSpec { name: "Uniforms", yields: false, halves: &[], params: &[ParamSpec { name: "values", ty: "{ number }", optional: true }], ret: "string?" },
        MethodSpec { name: "SetUniforms", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }, ParamSpec { name: "values", ty: "{ number }", optional: false }, ParamSpec { name: "offset", ty: "integer", optional: true }], ret: "boolean" },
        MethodSpec { name: "ReleaseUniforms", yields: false, halves: &[], params: &[ParamSpec { name: "id", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "SetWindowShader", yields: false, halves: &[], params: &[ParamSpec { name: "target", ty: "ShaderTarget", optional: false }, ParamSpec { name: "spec", ty: "WindowShaderSpec", optional: false }], ret: "Contribution" },
        MethodSpec { name: "SetWindowFilter", yields: false, halves: &[], params: &[ParamSpec { name: "target", ty: "ShaderTarget", optional: false }, ParamSpec { name: "filter", ty: "ColorFilterSpec", optional: false }, ParamSpec { name: "order", ty: "number", optional: true }], ret: "Contribution" },
    ],
    signals: &[],
};

/// Static contract descriptor for the `Secrets` service.
pub static SECRETS_SERVICE: ServiceSpec = ServiceSpec {
    name: "Secrets",
    halves: &[Half::Window, Half::App],
    fields: &[],
    methods: &[
        MethodSpec { name: "Available", yields: false, halves: &[], params: &[], ret: "boolean" },
        MethodSpec { name: "GetAsync", yields: true, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "string?" },
        MethodSpec { name: "SetAsync", yields: true, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }, ParamSpec { name: "value", ty: "string", optional: false }], ret: "boolean" },
        MethodSpec { name: "DeleteAsync", yields: true, halves: &[], params: &[ParamSpec { name: "key", ty: "string", optional: false }], ret: "boolean" },
    ],
    signals: &[],
};

impl ServiceName {
    /// Static contract descriptor for this service.
    pub fn spec(self) -> &'static ServiceSpec {
        match self {
            Self::Sessions => &SESSIONS_SERVICE,
            Self::Models => &MODELS_SERVICE,
            Self::Server => &SERVER_SERVICE,
            Self::Servers => &SERVERS_SERVICE,
            Self::Http => &HTTP_SERVICE,
            Self::Process => &PROCESS_SERVICE,
            Self::Store => &STORE_SERVICE,
            Self::Contracts => &CONTRACTS_SERVICE,
            Self::Console => &CONSOLE_SERVICE,
            Self::Toast => &TOAST_SERVICE,
            Self::Popover => &POPOVER_SERVICE,
            Self::Dialog => &DIALOG_SERVICE,
            Self::Tabs => &TABS_SERVICE,
            Self::Menu => &MENU_SERVICE,
            Self::Layout => &LAYOUT_SERVICE,
            Self::Links => &LINKS_SERVICE,
            Self::Commands => &COMMANDS_SERVICE,
            Self::Theme => &THEME_SERVICE,
            Self::App => &APP_SERVICE,
            Self::System => &SYSTEM_SERVICE,
            Self::Notifications => &NOTIFICATIONS_SERVICE,
            Self::Workspace => &WORKSPACE_SERVICE,
            Self::Diff => &DIFF_SERVICE,
            Self::Terminal => &TERMINAL_SERVICE,
            Self::Browser => &BROWSER_SERVICE,
            Self::Composer => &COMPOSER_SERVICE,
            Self::Office => &OFFICE_SERVICE,
            Self::Updater => &UPDATER_SERVICE,
            Self::Diagnostics => &DIAGNOSTICS_SERVICE,
            Self::Power => &POWER_SERVICE,
            Self::Qr => &QR_SERVICE,
            Self::Askpass => &ASKPASS_SERVICE,
            Self::Images => &IMAGES_SERVICE,
            Self::Video => &VIDEO_SERVICE,
            Self::Audio => &AUDIO_SERVICE,
            Self::I18n => &I18N_SERVICE,
            Self::WebSocket => &WEB_SOCKET_SERVICE,
            Self::Plugins => &PLUGINS_SERVICE,
            Self::Embeds => &EMBEDS_SERVICE,
            Self::Windows => &WINDOWS_SERVICE,
            Self::Timeline => &TIMELINE_SERVICE,
            Self::Comments => &COMMENTS_SERVICE,
            Self::Shaders => &SHADERS_SERVICE,
            Self::Secrets => &SECRETS_SERVICE,
        }
    }

    /// Returns the canonical contract error when this service is requested in a disallowed `half`.
    /// Checks `ServiceName::halves()` directly so callers do not pull unused `*_SERVICE` tables into the binary.
    pub fn check_half(self, half: Half) -> Result<(), String> {
        if self.halves().contains(&half) {
            Ok(())
        } else {
            Err(crate::service_half_error(self.as_str(), half))
        }
    }

    /// Static signal property names available on this service in `half`.
    pub fn signals_for(self, half: Half) -> &'static [&'static str] {
        match self {
            Self::Sessions => &["Changed", "RoutedChanged"],
            Self::Models => &["Changed"],
            Self::Server => &["Connected"],
            Self::Servers => &["Changed"],
            Self::Http => &[],
            Self::Process => &[],
            Self::Store => &[],
            Self::Contracts => &[],
            Self::Console => &[],
            Self::Toast => &[],
            Self::Popover => &[],
            Self::Dialog => &[],
            Self::Tabs => match half {
                Half::Window => &["Changed"],
                Half::App => &[],
            },
            Self::Menu => &[],
            Self::Layout => &[],
            Self::Links => &[],
            Self::Commands => &[],
            Self::Theme => &["Changed"],
            Self::App => match half {
                Half::Window => &["LocaleChanged", "ReducedMotionChanged", "HostWindowClosed", "RouteChanged", "VisibilityChanged"],
                Half::App => &["LocaleChanged", "ReducedMotionChanged", "BeforeQuit", "HostWindowClosed"],
            },
            Self::System => &[],
            Self::Notifications => &[],
            Self::Workspace => &["FileChanged", "Removed"],
            Self::Diff => match half {
                Half::Window => &["Changed"],
                Half::App => &[],
            },
            Self::Terminal => &[],
            Self::Browser => match half {
                Half::Window => &["Changed", "Picked"],
                Half::App => &[],
            },
            Self::Composer => match half {
                Half::Window => &["PickerChanged", "TextChanged", "FocusChanged", "Submitted"],
                Half::App => &[],
            },
            Self::Office => &[],
            Self::Updater => &["StateChanged"],
            Self::Diagnostics => &[],
            Self::Power => &[],
            Self::Qr => &[],
            Self::Askpass => &[],
            Self::Images => &[],
            Self::Video => match half {
                Half::Window => &["Changed"],
                Half::App => &[],
            },
            Self::Audio => &[],
            Self::I18n => &["Changed"],
            Self::WebSocket => &[],
            Self::Plugins => &[],
            Self::Embeds => match half {
                Half::Window => &["Changed", "Message"],
                Half::App => &[],
            },
            Self::Windows => match half {
                Half::Window => &["Changed"],
                Half::App => &[],
            },
            Self::Timeline => match half {
                Half::Window => &["Changed", "ActiveMessageChanged"],
                Half::App => &[],
            },
            Self::Comments => match half {
                Half::Window => &["Changed"],
                Half::App => &[],
            },
            Self::Shaders => &[],
            Self::Secrets => &[],
        }
    }

    /// Capability declared in `contract.json` for acquiring this service, if any.
    pub fn required_capability(self) -> Option<Capability> {
        match self {
            Self::Http => Some(Capability::Network),
            Self::Process => Some(Capability::Process),
            Self::Terminal => Some(Capability::Terminal),
            Self::Browser => Some(Capability::Embeds),
            Self::Power => Some(Capability::Power),
            Self::Askpass => Some(Capability::Process),
            Self::WebSocket => Some(Capability::Network),
            Self::Embeds => Some(Capability::Embeds),
            Self::Windows => Some(Capability::Windows),
            Self::Secrets => Some(Capability::Secrets),
            _ => None,
        }
    }

    /// Whether acquiring this service requires a built-in/privileged plugin tier.
    pub fn requires_builtin_tier(self) -> bool {
        matches!(self, Self::Updater)
    }

    /// Static read-only field property names on this service.
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Sessions => &[],
            Self::Models => &[],
            Self::Server => &[],
            Self::Servers => &[],
            Self::Http => &[],
            Self::Process => &[],
            Self::Store => &[],
            Self::Contracts => &[],
            Self::Console => &[],
            Self::Toast => &[],
            Self::Popover => &[],
            Self::Dialog => &[],
            Self::Tabs => &[],
            Self::Menu => &[],
            Self::Layout => &[],
            Self::Links => &[],
            Self::Commands => &[],
            Self::Theme => &[],
            Self::App => &["Version", "Channel", "Platform", "Commit", "BetaNotes"],
            Self::System => &[],
            Self::Notifications => &[],
            Self::Workspace => &[],
            Self::Diff => &[],
            Self::Terminal => &[],
            Self::Browser => &[],
            Self::Composer => &[],
            Self::Office => &[],
            Self::Updater => &[],
            Self::Diagnostics => &[],
            Self::Power => &[],
            Self::Qr => &[],
            Self::Askpass => &[],
            Self::Images => &[],
            Self::Video => &[],
            Self::Audio => &[],
            Self::I18n => &[],
            Self::WebSocket => &[],
            Self::Plugins => &[],
            Self::Embeds => &[],
            Self::Windows => &[],
            Self::Timeline => &[],
            Self::Comments => &[],
            Self::Shaders => &[],
            Self::Secrets => &[],
        }
    }
}
