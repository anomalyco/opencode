// OpenCode plugin contract 1.24: TypeScript ambient declarations for Psychoscript JS plugins.
// Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.
// Type-check plugins with `tsc --noEmit -p plugins/tsconfig.json`.

// Semantic tokens ---------------------------------------------------------------------------------

/** A theme color by meaning. The host resolves it for the current theme and color scheme. */
type SemanticToken =
    | "bg-base" // The window's base background.
    | "bg-weak" // A background one step quieter than `bg-base`, such as a sidebar.
    | "bg-strong" // A background one step stronger than `bg-base`, such as a title bar.
    | "surface-1" // The first raised layer: cards and grouped lists.
    | "surface-2" // The second raised layer: controls on a card.
    | "surface-3" // The third raised layer: a control's track, such as an off switch.
    | "surface-4" // The fourth raised layer: the strongest fill a control uses.
    | "surface-hover" // The fill of a row or button under the pointer.
    | "surface-press" // The fill of a row or button while it is pressed.
    | "surface-selected" // The fill of a selected row or tab.
    | "surface-inverse" // A high-contrast inverse fill, such as a progress bar fill or solid contrast indicator. Since 1.5.
    | "text-strong" // Headings and the most important text.
    | "text-base" // Body text.
    | "text-weak" // Secondary text: descriptions and labels.
    | "text-weaker" // Tertiary text: hints, placeholders and timestamps.
    | "text-muted" // Secondary text in the app's chrome: header figures' labels, menu row names, tab titles. Hosts without a separate chrome scale use `text-weak`.
    | "text-faint" // Quiet figures and hints in the app's chrome, such as a header's counts. Hosts without a separate chrome scale use `text-weaker`.
    | "text-chrome" // Text in the app's chrome at full strength: menu and popover rows, header titles, list items. Hosts without a separate chrome scale use `text-strong`.
    | "text-on-accent" // Text on an `accent` fill.
    | "text-interactive" // Links and other interactive text.
    | "icon-strong" // An icon that needs emphasis.
    | "icon-base" // The default icon color.
    | "icon-weak" // A secondary icon.
    | "icon-weaker" // A decorative or disabled icon.
    | "icon-on-accent" // An icon on an `accent` fill.
    | "border-strong" // A strong border, such as a focused field's outline.
    | "border-base" // The default border.
    | "border-weak" // A hairline divider or a card's border.
    | "border-focus" // The keyboard focus ring.
    | "accent" // The brand accent: primary buttons and switches that are on.
    | "accent-hover" // An `accent` fill under the pointer.
    | "accent-subtle" // A quiet accent tint, such as a selected chip's fill.
    | "status-success" // Done or passing.
    | "status-warning" // Needs attention.
    | "status-danger" // Failed, blocked or destructive.
    | "status-info" // Neutral information.
    | "status-success-bg" // A tinted background for success callouts and banners. Since 1.5.
    | "status-warning-bg" // A tinted background for warning callouts and banners. Since 1.5.
    | "status-danger-bg" // A tinted background for danger callouts and banners. Since 1.5.
    | "status-info-bg" // A tinted background for informational callouts and banners. Since 1.5.
    | "status-danger-strong" // High-contrast danger ink for text and indicators on light or tinted danger surfaces. Since 1.5.
    | "avatar-orange" // A letter tile's fill, as the app's project avatars draw: the first of eight a name hashes to.
    | "avatar-yellow" // A letter tile's fill, the second of eight.
    | "avatar-cyan" // A letter tile's fill, the third of eight.
    | "avatar-green" // A letter tile's fill, the fourth of eight.
    | "avatar-red" // A letter tile's fill, the fifth of eight.
    | "avatar-pink" // A letter tile's fill, the sixth of eight.
    | "avatar-blue" // A letter tile's fill, the seventh of eight.
    | "avatar-purple" // A letter tile's fill, the eighth of eight.
    | "avatar-text" // The letter on a tile.
    | "avatar-ring" // The hairline inside a tile's edge.
    | "markdown-heading" // Markdown heading text color. Since 1.15.
    | "markdown-strong" // Markdown bold/strong text color. Since 1.15.
    | "markdown-emph" // Markdown italic/emphasis text color. Since 1.15.
    | "markdown-quote" // Markdown blockquote text color. Since 1.15.
    | "markdown-code" // Markdown inline code text color. Since 1.15.
;

// Enums -------------------------------------------------------------------------------------------

/** Which half of a plugin runs the code. */
type Half = "window" | "app";

/** The operating system the host runs on. */
type Platform = "windows" | "macos" | "linux" | "web";

/** The app build's release channel. */
type Channel = "local" | "dev" | "beta" | "prod";

/** A light or dark color scheme. */
type ColorScheme = "light" | "dark";

/** User-selected appearance scheme preference. */
type ThemeScheme = "light" | "dark" | "system";

/** A status color for an icon or a pill. */
type Tone = "success" | "warning" | "danger" | "accent";

/** A toast's tone. */
type ToastVariant = "default" | "success" | "error" | "loading";

/** The section of Settings › Shortcuts that lists a command. */
type CommandSection = "general" | "session" | "navigation" | "model" | "terminal" | "prompt";

/** Where a panel's narrow-screen view is offered. */
type PanelMobileKind = "tab" | "menu" | "drawer";

/** A host menu a menu item joins. */
type MenuName = "session.panel" | "server.add" | "server.row" | "session.message" | "session.row" | "composer.add";

/** A submenu of the app menu bar. */
type MenubarMenu = "app" | "file" | "edit" | "view" | "go" | "window" | "help";

/** A fixed place in the app's shell that a slot fills. */
type SlotName = "window.bottom" | "window.right" | "session.header" | "session.location.menu" | "session.panel.end" | "session.panel.new" | "session.panel.new.list" | "home.main" | "new-session.composer.after" | "session.message.footer" | "session.message.menu" | "sidebar.section" | "sidebar.header" | "sidebar.footer" | "window.overlay" | "window.top" | "composer.before" | "composer.toolbar" | "titlebar.end";

/** A host settings page a settings page can add a section to. */
type HostSettingsPage = "general" | "servers";

/** Where a contributed server stands. */
type ServerState = "stopped" | "starting" | "auth" | "ready" | "failed" | "incompatible";

/** Where a plugin's panel tab is in a session. */
type PanelState = "closed" | "listed" | "selected" | "visible";

/** How a layout change moves. */
type Transition = "default" | "none";

/** How hover and press fills change. */
type HoverTransition = "default" | "instant";

/** A side of an anchor. */
type Side = "top" | "bottom" | "left" | "right";

/** Alignment along an edge or an axis. */
type Align = "start" | "center" | "end";

/** How a stack places its children across its axis. */
type UiAlign = "start" | "center" | "end" | "stretch";

/** How a stack places its children along its axis. */
type UiJustify = "start" | "center" | "end" | "between";

/** How a `ui.frame` container arranges its children. */
type UiDirection = "col" | "row" | "box";

/** The edge of a panel its file sidebar sits on. */
type PanelSidebarSide = "start" | "end";

/** Which picker overlay the composer currently has open. */
type ComposerPicker = "agent" | "model" | "effort" | "speed" | "project";

/** A text weight. */
type FontWeight = "regular" | "medium" | "semibold" | "bold" | number;

/** One of the user's font choices. */
type FontFamily = "sans" | "mono";

/** A button's look, as the app's own buttons. */
type ButtonVariant = "neutral" | "contrast" | "primary" | "ghost" | "ghost-muted" | "outline" | "danger" | "submit";

/** A control's size. */
type ControlSize = "small" | "normal" | "large";

/** A shadow from the app's elevation scale. */
type Elevation = "raised" | "floating" | "overlay";

/** An element's accessibility role. */
type Role = "none" | "group" | "region" | "button" | "link" | "switch" | "checkbox" | "radio" | "tab" | "list" | "listitem" | "heading" | "img" | "status" | "timer" | "alert";

/** The state of a contract another plugin provides. */
type LiveState = "pending" | "active" | "inactive" | "failed";

/** The state of a cached server read. */
type ResourceStatus = "loading" | "ready" | "error";

/** An HTTP method. */
type HttpMethod = "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD";

/** A process's output stream. */
type ProcessStream = "stdout" | "stderr";

/** How a process encodes its output. */
type TextEncoding = "utf8" | "utf16le" | "bytes";

/** How a diff lays out its changes. */
type DiffMode = "split" | "unified";

/** What a diff compares. */
type DiffSource = "git" | "branch" | "turn" | "custom";

/** How a diff's read went. */
type DiffStatus = "loading" | "ready" | "no-vcs" | "offline" | "error";

/** How a file or folder changed. */
type ChangeKind = "add" | "del" | "mix";

/** A pane of the session's side region. */
type PanelPane = "side" | "bottom" | "dock";

/** A text field's look. */
type FieldVariant = "default" | "filter" | "bare";

/** Where the browser engine stands. */
type BrowserEngineState = "unsupported" | "missing" | "downloading" | "verifying" | "paused" | "failed" | "starting" | "ready";

/** A page zoom step. */
type BrowserZoom = "in" | "out" | "reset";

/** How an image fills its box. */
type ImageFit = "contain" | "cover" | "fill";

/** Where an image stands (`Images.State`): an explicit machine, loading then loaded or failed. */
type ImageStatus = "loading" | "loaded" | "failed";

/** Where a video handle stands (`Video.State`): an explicit machine. */
type VideoStatus = "loading" | "ready" | "playing" | "ended" | "failed";

/** An Office document's format. */
type OfficeKind = "docx" | "xlsx" | "pptx";

/** A toast button's look. */
type ToastActionVariant = "primary" | "secondary";

/** What an Office file's first bytes are. */
type OfficeSignature = "zip" | "compound" | "other" | "unreadable";

/** Where the app updater stands. */
type UpdaterPhase = "disabled" | "idle" | "checking" | "up-to-date" | "downloading" | "ready" | "download-required" | "installed" | "installing" | "error";

/** The step a staging release is at, while `UpdaterState.progress` says how far it is. */
type UpdaterStage = "downloading" | "patching" | "unpacking" | "verifying";

/** What a `UiEvent` reports. */
type UiEventKind = "press" | "middle-press" | "hover" | "submit" | "change" | "select" | "visible-rows" | "pointer-down" | "pointer-move" | "pointer-up" | "scroll" | "key-down" | "key-up" | "drag" | "link" | "layout";

/** A pointer drag gesture's phase (`onDrag`). */
type DragPhase = "down" | "move" | "up";

/** A kind of menu entry. */
type MenuEntryKind = "item" | "group" | "separator";

/** A dialog's size: one of Desktop's four presets, each clamped to the window. */
type DialogSize = "normal" | "tall" | "large" | "x-large" | "fullscreen" | "small" | "medium";

/** How `Layout.OpenPanel` places or activates a panel tab. */
type OpenPanelMode = "open" | "preview" | "append" | "select";

/** Where a dragged item lands relative to a `ui.dropZone`. */
type DropPlacement = "before" | "inside" | "after";

/** Orientation of a `ui.splitPane`. */
type SplitDirection = "horizontal" | "vertical";

/** Which modal overlay layer a plugin dialog sits in. */
type DialogLayer = "standard" | "elevated";

/** What a declared store keeps a value for. */
type StoreScope = "global" | "session";

/** How `ui.progressCircle` draws, as the app's ProgressCircle. */
type ProgressAppearance = "compact" | "indicator";

/** How serious a console line is. */
type ConsoleLevel = "info" | "warn" | "error";

/** Which way the interface language reads. */
type TextDirection = "ltr" | "rtl";

/** A CLDR plural category: which form of a counted message the language uses for a count. */
type PluralCategory = "zero" | "one" | "two" | "few" | "many" | "other";

/** A date and time format, as the app writes dates. */
type DateStyle = "time" | "monthDay" | "monthDayYear" | "dateTime" | "monthDayTime" | "monthDayYearTime" | "monthDayTimeZone" | "timeZone";

/** A unit of relative time. */
type TimeUnit = "second" | "minute" | "hour" | "day" | "week" | "month" | "year";

/** What a number means. */
type NumberStyle = "decimal" | "percent" | "currency";

/** How a number is written. */
type NumberNotation = "standard" | "compact";

/** Whether a window tab holds a session or a new-session draft. */
type TabKind = "session" | "draft";

/** Where a plugin WebSocket connection stands. */
type WsState = "connecting" | "open" | "closing" | "closed";

/** Whether a timeline turn summary represents a user prompt or an assistant reply. */
type TurnRole = "user" | "assistant";

/** Visual style for inline composer ghost text. */
type GhostTextKind = "suggestion" | "hint" | "status";

/** How submitting the active composer currently delivers a prompt. */
type ComposerDelivery = "send" | "steer" | "queue";

/** Assistive technology announcement priority for `App.Announce`. */
type AnnouncePoliteness = "polite" | "assertive";

/** Which side of a diff a draft line comment attaches to. */
type CommentSide = "old" | "new";

/** File change status for entries passed to `Diff.FromFiles`. */
type CustomDiffFileStatus = "added" | "modified" | "deleted" | "renamed";

/** Output encoding returned by `AudioCaptureHandle.StopAsync`. */
type AudioCaptureFormat = "wav" | "pcm16";

/** Which notification preference and sound category a plugin notification follows. */
type NotificationVariant = "default" | "error";

/** Why a plugin half is being disposed (`ctx.Disposing`). */
type DisposeReason = "quit" | "reload" | "disable" | "window-close";

/** Detailed activity status of a session, distinguishing waiting-for-input from active work. */
type SessionStatus = "idle" | "busy" | "waiting-permission" | "waiting-question" | "error";

/** How `Http.FetchAsync` returns the response body. */
type HttpResponseType = "text" | "bytes";

/** The resolved physical pane. `dock` is an opening preference, never a resolved pane. */
type ResolvedPanelPane = "side" | "split" | "bottom";

/** Which native GPU vector chart `ui.perfChart` renders from the window's live performance snapshot. */
type PerfChartKind = "histogram" | "alloc" | "tapeH" | "tapeV" | "stageRing" | "memorySpark" | "memorySparkMini";

/** A privileged host capability a plugin requests in `plugin.toml` (`capabilities = [...]`). Third-party and package plugins are default-deny and must declare every privileged capability they use. */
type Capability = "process" | "network" | "workspace-write" | "terminal" | "server-write" | "servers" | "secrets" | "embeds" | "windows" | "microphone" | "clipboard-read" | "power" | "server-rpc" | "shaders";

/** Shell region a plugin window shader or color filter attaches to. */
type ShaderTarget = "window" | "content" | "sidebar" | "timeline";

/** Asynchronous GPU compilation state of a custom WGSL shader. */
type ShaderStatus = "pending" | "ready" | "failed" | "missing";

/** Fallback presentation while a shader pipeline compiles asynchronously. */
type ShaderPending = "unshaded" | "hidden";

/** Placement mode for an auxiliary shader texture inside the element bounds. */
type ShaderTextureFit = "fit" | "fill" | "stretch";

// Opaque host types -------------------------------------------------------------------------------

/** An element a `ui.*` constructor built. Pass it to a parent or return it from a render. */
interface UiNode {
    readonly __opencodeBrand: "UiNode";
}

/** An image the host holds, for `ui.image` and `ui.surface`. */
interface ImageId {
    readonly __opencodeBrand: "ImageId";
}

/** A video playback handle from the `Video` service, for `ui.video`. */
interface VideoId {
    readonly __opencodeBrand: "VideoId";
}

/** What `plugin.defineWindow` and `plugin.defineApp` return. Export it from the entry module (`module.exports = ...`). */
interface PluginHalf {
    readonly __opencodeBrand: "PluginHalf";
}

// Aliases, records and host objects ---------------------------------------------------------------

/** A literal `#RRGGBB` or `#RRGGBBAA` color string (or validated via `ui.hex(...)`). Prefer a `SemanticToken`: a literal color does not follow the theme. */
type HexColor = `#${string}`;

/** A semantic token, or a literal `#RRGGBB` / `#RRGGBBAA` hex color. */
type Color = SemanticToken | HexColor;

/** Built-in icon names shipped by the host theme and native plugin icons. */
type BuiltinIconName =
    | "align-right"
    | "appearance"
    | "archive"
    | "arrow-down-to-line"
    | "arrow-left"
    | "arrow-right"
    | "arrow-undo-down"
    | "arrow-up"
    | "arrow-up-right"
    | "brain"
    | "branch"
    | "branch-out"
    | "bubble-5"
    | "bullet-list"
    | "check"
    | "check-small"
    | "checklist"
    | "chevron-double-right"
    | "chevron-down"
    | "chevron-grabber-vertical"
    | "chevron-left"
    | "chevron-right"
    | "circle-ban-sign"
    | "circle-ban-sign-bold"
    | "circle-check"
    | "circle-check-bold"
    | "circle-exclamation"
    | "circle-x"
    | "circle-xmark"
    | "clock"
    | "close"
    | "close-small"
    | "cloud-upload"
    | "code"
    | "code-lines"
    | "code-slash"
    | "collapse"
    | "comment"
    | "console"
    | "copy"
    | "cube"
    | "dash"
    | "dash-bold"
    | "discord"
    | "dot-grid"
    | "download"
    | "edit"
    | "edit-small-2"
    | "enter"
    | "expand"
    | "extensions"
    | "eye"
    | "file-document"
    | "file-tree"
    | "file-tree-active"
    | "filetree"
    | "fill-triangle-down"
    | "flask"
    | "folder"
    | "folder-add-left"
    | "fork"
    | "github"
    | "glasses"
    | "globe"
    | "graduation-cap"
    | "grid-plus"
    | "help"
    | "help-bold"
    | "info"
    | "keyboard"
    | "layout-bottom"
    | "layout-bottom-full"
    | "layout-bottom-partial"
    | "layout-left"
    | "layout-left-full"
    | "layout-left-partial"
    | "layout-right"
    | "layout-right-full"
    | "layout-right-partial"
    | "link"
    | "lock"
    | "magnifying-glass"
    | "magnifying-glass-menu"
    | "mcp"
    | "menu"
    | "minus"
    | "models"
    | "monitor"
    | "new-session"
    | "new-session-active"
    | "notifications"
    | "open-file"
    | "outline-arrow-left"
    | "outline-arrow-right"
    | "outline-arrow-to-corner-top-right"
    | "outline-arrow-up-right"
    | "outline-audio"
    | "outline-brain"
    | "outline-browser-annotate"
    | "outline-chevron-down"
    | "outline-chevron-right"
    | "outline-code-brackets"
    | "outline-console"
    | "outline-cookie"
    | "outline-copy"
    | "outline-dots"
    | "outline-expand"
    | "outline-eye"
    | "outline-eye-slash"
    | "outline-globe"
    | "outline-globe-plus"
    | "outline-hexagonal-warning"
    | "outline-list-changelog"
    | "outline-magnifier-minus"
    | "outline-magnifier-plus"
    | "outline-maximize"
    | "outline-pair"
    | "outline-photo"
    | "outline-quote"
    | "outline-reset"
    | "outline-rotate-clockwise"
    | "outline-share"
    | "outline-sliders"
    | "outline-square-arrow"
    | "outline-steer"
    | "outline-text"
    | "outline-trash"
    | "outline-undo"
    | "outline-video"
    | "outline-wave-audio"
    | "outline-worktree"
    | "outline-xmark"
    | "pencil-line"
    | "photo"
    | "plus"
    | "plus-small"
    | "post-skill"
    | "prompt"
    | "providers"
    | "refresh"
    | "reset"
    | "review"
    | "review-active"
    | "review-arrow-left"
    | "review-arrow-right"
    | "review-collapse-lines"
    | "review-expand-lines"
    | "review-split"
    | "review-unified"
    | "select-chevron"
    | "select-element"
    | "selector"
    | "server"
    | "settings-gear"
    | "share"
    | "shield"
    | "sidebar"
    | "sidebar-active"
    | "sliders"
    | "speech-bubble"
    | "split"
    | "square-arrow-top-right"
    | "status"
    | "status-active"
    | "stop"
    | "task"
    | "terminal"
    | "terminal-active"
    | "text-wrap"
    | "trash"
    | "unified"
    | "warning"
    | "warning-bold"
    | "waveform"
    | "window-analytics"
    | "window-cursor"
    | "workspace"
    | "workspace-isolated"
    | "workspace-new"
    | "xmark-small"
;

/** The name of one of the app's icons, such as `"circle-check"`, `file:<name>` for the type icon of a file so named, or `<plugin>:<name>` for an icon declared by another plugin. A plugin's own `icons/<name>.svg` files go by their file name and win over the app's wherever that plugin names an icon: its `ui.*` nodes and every icon field it hands the host (a settings page, composer pill, titlebar item, session panel tab, closed tab, launcher, mobile view, or code block action). Each is a sanitized SVG document whose `viewBox` (or `width` and `height`) frames safe vector geometry and optional SMIL animation elements (`animate`, `animateTransform`, `set`, held on frame 0 under reduced motion) drawn with `currentColor`. Malformed, oversized, or disallowed SVGs fall back to a default icon. */
type IconName = BuiltinIconName | `file:${string}` | `${string}:${string}` | (string & {});

/** A memo's version. The host rebuilds the memo only when it changes. */
type MemoVersion = string | number | boolean | null | undefined;

/** A length in logical points, `"full"` to fill the parent, or a percentage string such as `"50%"`. */
type UiSize = number | "full" | `${number}%`;

/** An event handler function passed to an `on*` property (plain JS function or wrapped with `view.Handler`). May be `async` and `await` Promises. */
type UiHandler = (event: UiEvent) => void;

/** A scheduled task handle returned by `task.spawn`, `task.defer`, or `task.delay`. */
interface TaskHandle {
    /** Cancels this scheduled task. */
    cancel(): void;
}

/** An event source. Connections disconnect on their own when the plugin half that made them goes away. */
interface Signal<T extends unknown[] = []> {
    /** Calls `callback` on every fire; the callback may be `async` and `await` Promises. */
    Connect(callback: (...args: T) => void): Connection;
    /** Calls `callback` on the next fire only. */
    Once(callback: (...args: T) => void): Connection;
    /** Resolves on the next fire with its values. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    Wait(): Promise<T extends [] ? void : T extends [infer Single] ? Single : T>;
}

/** A signal a plugin fires itself, from `ctx.CreateSignal()`. Its version counts fires: put it in a memo's version. */
interface ScriptSignal<T extends unknown[] = []> {
    /** Calls `callback` on every fire; the callback may be `async` and `await` Promises. */
    Connect(callback: (...args: T) => void): Connection;
    /** Calls `callback` on the next fire only. */
    Once(callback: (...args: T) => void): Connection;
    /** Resolves on the next fire with its values. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    Wait(): Promise<T extends [] ? void : T extends [infer Single] ? Single : T>;
    /** Fires the signal, adds 1 to its version and asks the window to redraw. */
    Fire(...args: T): void;
    /** How many times the signal fired. */
    Version(): number;
}

/** One connection to a signal. */
interface Connection {
    /** False once disconnected. */
    readonly Connected: boolean;
    /** Stops the callback. Does nothing when already disconnected. */
    Disconnect(): void;
}

/** A contribution a plugin added. The host withdraws it when the plugin half goes away. */
interface Contribution {
    /** Removes the contribution now. */
    Withdraw(): void;
    /** Asks the host to call the contribution's `show`, `list` or `render` again. */
    Refresh(): void;
}

/** A contract another plugin provides, followed live. */
interface Live<T = any> {
    /** The provider's state. */
    State(): LiveState;
    /** The provided value while the state is `active`. */
    Get(): T | null;
    /** Changes on every state change and every new value: put it in a memo's version. */
    Generation(): number;
    /** Fires on every state change and every new value. */
    readonly Changed: Signal<[LiveState]>;
}

/** What a render callback receives first. Render callbacks must be synchronous. */
interface View {
    /**
     * True when the active color scheme is dark.
     * @since 1.15
     */
    readonly dark: boolean;
    /**
     * True when reduced motion is enabled by system preference, app setting, or `--reduced-motion`.
     * @since 1.14
     */
    readonly reducedMotion: boolean;
    /** Returns the subtree `build` returns, and calls `build` again only when `version` changes. An unchanged frame costs no script call. Keep `key` unique within the render. */
    Memo(key: string, version: MemoVersion, build: () => UiNode | null | undefined): UiNode | null;
    /** Identity helper wrapping `callback` for an `on*` property. Plain JS functions may also be passed directly. The handler may be `async`, so it may `await` `Async` methods and `task.wait`. */
    Handler(callback: UiHandler): UiHandler;
}

/** What a handler receives. */
interface UiEvent {
    /** What happened. */
    kind: UiEventKind;
    /** The `key` of the element the event came from. */
    key?: string;
    /** A `hover` event: true as the pointer enters, false as it leaves. */
    entered?: boolean;
    /** A `submit` event: the field's text. */
    text?: string;
    /** A `change` event: the new state. */
    checked?: boolean;
    /** A `select` event: the picked path. */
    path?: string;
    /** A `change` event of `ui.segmented`/`ui.tabs`/`ui.select`: the picked item's id. */
    value?: string;
    /** A `visible-rows` event: the first visible row (0-based). */
    first?: number;
    /** A `visible-rows` event: the last visible row. */
    last?: number;
    /** Shift was held. */
    shift?: boolean;
    /** Alt (Option) was held. */
    alt?: boolean;
    /** The platform's command key was held: Ctrl, or Cmd on macOS. */
    mod?: boolean;
    /**
     * Surface pointer/scroll x in logical element points. A `layout` event: the frame's left edge in window points.
     * @since 1.14
     */
    x?: number;
    /**
     * Surface pointer/scroll y in logical element points. A `layout` event: the frame's top edge in window points.
     * @since 1.14
     */
    y?: number;
    /**
     * Normalized horizontal surface coordinate in `[0, 1]`.
     * @since 1.14
     */
    nx?: number;
    /**
     * Normalized vertical surface coordinate in `[0, 1]`.
     * @since 1.14
     */
    ny?: number;
    /**
     * Surface width in logical points. A `layout` event: the frame's width.
     * @since 1.14
     */
    width?: number;
    /**
     * Surface height in logical points. A `layout` event: the frame's height.
     * @since 1.14
     */
    height?: number;
    /**
     * Pointer button name (`left`, `right`, `middle`, `back`, `forward`, `other`, `none`).
     * @since 1.14
     */
    button?: string;
    /**
     * Bitmask of pressed pointer buttons (1=left, 2=right, 4=middle, 8=back, 16=forward, 32=other).
     * @since 1.14
     */
    buttons?: number;
    /**
     * True when the surface pointer/scroll point falls inside the fitted image content rect.
     * @since 1.14
     */
    inside?: boolean;
    /**
     * Control key was held.
     * @since 1.14
     */
    ctrl?: boolean;
    /**
     * Meta (Command on macOS, Super/Win elsewhere) was held.
     * @since 1.14
     */
    meta?: boolean;
    /**
     * Horizontal scroll delta in logical points.
     * @since 1.14
     */
    dx?: number;
    /**
     * Vertical scroll delta in logical points.
     * @since 1.14
     */
    dy?: number;
    /**
     * True for trackpad/pixel-precise scroll deltas.
     * @since 1.14
     */
    precise?: boolean;
    /**
     * Matched key or chord name for `ui.frame` `onKey`.
     * @since 1.15
     */
    keyName?: string;
    /**
     * Drag-and-drop payload string for `ui.dragItem` and `ui.dropZone`.
     * @since 1.15
     */
    data?: string;
    /**
     * Drag-and-drop group name for `ui.dragItem` and `ui.dropZone`.
     * @since 1.15
     */
    group?: string;
    /**
     * Drop placement (`before`, `inside`, or `after`) for `ui.dropZone`.
     * @since 1.15
     */
    placement?: DropPlacement;
    /**
     * Updated first-pane size in logical points for `ui.splitPane` `onResize`.
     * @since 1.15
     */
    size?: number;
    /**
     * True when a drag gesture ended via cancellation (Escape or focus loss).
     * @since 1.15
     */
    cancelled?: boolean;
    /**
     * Link target for an `onLink` event from `ui.rich`.
     * @since 1.15
     */
    href?: string;
    /**
     * Drag gesture phase (`down`, `move`, or `up`) for `onDrag`.
     * @since 1.15
     */
    phase?: DragPhase;
    /**
     * Maximum horizontal scroll offset in logical points for `onScroll`.
     * @since 1.15
     */
    maxX?: number;
    /**
     * Maximum vertical scroll offset in logical points for `onScroll`.
     * @since 1.15
     */
    maxY?: number;
    /**
     * Normalized horizontal drag fraction in `[0, 1]` for `onDrag`.
     * @since 1.15
     */
    fx?: number;
    /**
     * Normalized vertical fraction in `[0, 1]` for `onScroll` and `onDrag`.
     * @since 1.15
     */
    fy?: number;
    /**
     * Node identifier for `ui.tree` `onSelect` and `onToggle`.
     * @since 1.22
     */
    id?: string;
    /**
     * Next open state for `ui.collapsible` `onToggle`.
     * @since 1.22
     */
    open?: boolean;
    /**
     * Next expanded state for `ui.tree` `onToggle`.
     * @since 1.22
     */
    expanded?: boolean;
    /**
     * Numeric value emitted by `ui.slider` `onChange` (preserves `value?: string` for 1.21 compatibility).
     * @since 1.22
     */
    numberValue?: number;
    /**
     * True when a `ui.slider` `onChange` finishes a drag or keyboard step.
     * @since 1.22
     */
    committed?: boolean;
    /**
     * Next sort direction (`"asc"` or `"desc"`) for `ui.table` `onSort`.
     * @since 1.22
     */
    dir?: string;
    /**
     * Zero-based row index (`ui.table` `onRowPress`) or hovered point index (`ui.chart` `onHover`).
     * @since 1.22
     */
    index?: number;
    /**
     * Row record for `ui.table` `onRowPress`.
     * @since 1.22
     */
    row?: Record<string, any>;
    /**
     * Dropped local filesystem paths for `ui.frame` `onFileDrop`.
     * @since 1.22
     */
    paths?: string[];
    /**
     * True when the pasted clipboard payload includes an image (`ui.field` `onPaste`).
     * @since 1.22
     */
    hasImage?: boolean;
}

/** A host-owned text field's content: typing, IME, selection and undo stay in the host and survive a hot reload. */
interface Editor {
    /** The field's text. */
    Text(): string;
    /** Replaces the text and puts the caret at its end. */
    SetText(text: string): void;
    /** Changes whenever the text, selection, composition or focus does: put it in a memo's version. */
    Version(): number;
    /** Moves keyboard focus to the field. */
    Focus(): void;
    /** Takes keyboard focus from the field. */
    Blur(): void;
    /** Selects the whole text. */
    SelectAll(): void;
    /** The field has keyboard focus. */
    Focused(): boolean;
    /**
     * The current selection range in 0-based UTF-8 byte offsets.
     * @since 1.14
     */
    Selection(): EditorSelection;
    /**
     * Sets the selection range (or caret when start == stop) in 0-based UTF-8 byte offsets. Prefer `SetSelectionUtf16` for JavaScript `String` indices.
     * @since 1.14
     */
    SetSelection(start: number, stop: number): void;
    /**
     * The current selection range in 0-based UTF-16 code-unit offsets (matching JS `String.prototype.slice`).
     * @since 1.22
     */
    SelectionUtf16(): EditorSelection;
    /**
     * Sets the selection range (or caret when anchor == focus) in 0-based UTF-16 code-unit offsets, clamped to UTF-8 character boundaries. Returns true when changed.
     * @since 1.22
     */
    SetSelectionUtf16(anchor: number, focus: number): boolean;
    /**
     * Inserts text at the current caret or replaces the active selection, recording an undo step.
     * @since 1.14
     */
    Insert(text: string): void;
    /**
     * Undoes the most recent edit.
     * @since 1.14
     */
    Undo(): void;
    /**
     * Redoes the most recently undone edit.
     * @since 1.14
     */
    Redo(): void;
    /** Fires with the new text after each edit. */
    readonly Changed: Signal<[string]>;
    /** Fires with the text when the user presses Enter. */
    readonly Submitted: Signal<[string]>;
    /** Fires as the field takes keyboard focus (true) or loses it (false). */
    readonly FocusChanged: Signal<[boolean]>;
    /** Fires with a key the field's `keys` hands over (`ArrowUp`, `ArrowDown`, `Escape`) instead of handling it. */
    readonly KeyPressed: Signal<[string]>;
}

/** Size, spacing, position and accessibility: every `ui.*` node takes these. A props object frozen with `Object.freeze` is decoded once and its node copied after that, so keep styles many nodes share in frozen objects made once (`const LABEL = Object.freeze({ size: 13, color: "text-weak" })`). A node whose props are partly its own takes the frozen style first and a small object of its own props after it, laid over the style: `ui.row(ROW, { key: id, onPress: open }, children)`, `ui.text(words, LABEL, { color: ink })`, `ui.icon(name, ICON, { color: ink })`. Only those are decoded; a prop in both takes the second object's value. */
interface UiLayoutProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
}

/** Offsets from the parent's edges for an out-of-flow node. Give one or two per axis. */
interface UiPin {
    /** From the left edge. */
    left?: number;
    /** From the top edge. */
    top?: number;
    /** From the right edge. */
    right?: number;
    /** From the bottom edge. */
    bottom?: number;
}

/** A 2D coordinate or offset (`origin`, `offset`, `pressOffset`). */
interface UiPoint {
    /** Horizontal component. */
    x?: number;
    /** Vertical component. */
    y?: number;
}

/** A styled inline text segment for `ui.rich`. */
interface UiRichSegment {
    /** Segment text. */
    text: string | number;
    /** Text color override. */
    color?: Color;
    /** Renders in bold weight. */
    bold?: boolean;
    /** Explicit font weight (overrides `bold`). */
    weight?: FontWeight;
    /** Renders in italic style. */
    italic?: boolean;
    /** Renders in the monospace code font. */
    mono?: boolean;
    /** Font size override in points. */
    size?: number;
    /** Underline: `true` uses the segment's color, or pass a `Color`. */
    underline?: boolean | Color;
    /** Strikethrough: `true` uses the segment's color, or pass a `Color`. */
    strike?: boolean | Color;
    /** Non-empty link target delivered to `onLink` as `event.href`. */
    href?: string;
}

/** An entry in `ui.rich`'s segment list (`null`, `undefined`, and `false` are skipped). */
type UiRichItem = string | number | UiRichSegment | false | null | undefined;

/** A container's props: `ui.box`, `ui.row` and `ui.col`. */
interface UiBoxProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /** Draws the `surface-selected` fill and reports the selected state to assistive technology. */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Runs when a scrollable container (`scrollY` / `scrollX`) scrolls.
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
}

/** `ui.frame` props: a layout container whose border takes layout space snapped to device pixels (`box-sizing: border-box`). */
interface UiFrameProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /** Draws the `surface-selected` fill and reports the selected state to assistive technology. */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Runs when a scrollable container (`scrollY` / `scrollX`) scrolls.
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
    /** Stack direction: `"col"` (default), `"row"` or `"box"`. */
    direction?: UiDirection;
    /** Per-side border widths in points: `{ top, right, bottom, left }`. Overrides `borderWidth`. */
    borderSides?: number[];
    /**
     * The key of the element that takes focus when this frame leaves while focus is on it or inside it: one view of a popover handing focus to the control that leads back to it. That element, or its first focusable child; nothing happens when none shows.
     * @since 1.7
     */
    focusReturn?: string;
    /**
     * One Tab stop for the focusable controls inside, which the arrow keys move between, as a roving `tabindex` does: Up and Down with `role` `list`, `listbox`, `menu` or `tree`, Left and Right as well otherwise. Home and End go to the ends; a `list` or `tree` stops at its ends, the others wrap. In a `list`, `listbox`, `menu`, `tree` or `tablist`, typing moves to the first control whose label starts with it. Space presses the focused control, and in a list Return does too.
     * @since 1.7
     */
    focusGroup?: boolean;
    /**
     * Keys or modifier chords `onKey` takes while focus is on the frame or inside it, outside a text field: unmodified keys (`Enter`, `Escape`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End`, `PageUp`, `PageDown`, `Delete`, `Backspace`) or modified chords (`alt+ArrowUp`, `shift+ArrowLeft`, `mod+Enter`, etc.). A key it takes does nothing else there.
     * @since 1.7
     */
    keys?: string[];
    /**
     * Runs as a key or chord `keys` names is pressed, with its name in `event.keyName`.
     * @since 1.7
     */
    onKey?: UiHandler;
    /**
     * Runs on secondary click (right-click) with window coordinates `{ x, y }`.
     * @since 1.15
     */
    onContextMenu?: UiHandler;
    /**
     * Pins this frame to the top of its scroll viewport at the given point inset. Applies an opaque `bg-base` fill when `bg` is omitted.
     * @since 1.22
     */
    stickyTop?: number;
    /**
     * Native desktop only: runs when external files are dropped onto this frame, delivering `{ paths, x, y }`.
     * @since 1.22
     */
    onFileDrop?: UiHandler;
    /**
     * Runs after the frame is first drawn and whenever it moves or changes size, with `{ x, y, width, height }` in logical window points, border and padding included. Runs at most once per redraw, never for an unchanged rect, and stops when the frame leaves. Scrolling moves a frame, so compare `width` and `height` before redrawing if only the size matters. Needs a `key` unique in the surface.
     * @since 1.24
     */
    onLayout?: UiHandler;
}

/** Text styling: `ui.text`, `ui.rich`, and `ui.shimmer`. */
interface UiTextProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Font size in points. Defaults to 13. */
    size?: number;
    /** Weight. */
    weight?: FontWeight;
    /** Line height in points. */
    lineHeight?: number;
    /** Letter spacing in points. */
    tracking?: number;
    /** Text color. Defaults to `text-base`. */
    color?: Color;
    /** The code font. */
    mono?: boolean;
    /** Tabular figures. */
    tabular?: boolean;
    /** Wraps onto more lines. The default for text in a column. */
    wrap?: boolean;
    /** Keeps to one line. */
    noWrap?: boolean;
    /** Ends with an ellipsis when it does not fit. */
    truncate?: boolean;
    /** Fades out at the end when it does not fit, instead of an ellipsis. */
    fadeOut?: boolean;
    /** The user can select and copy it. */
    selectable?: boolean;
    /** Alignment within its box. */
    textAlign?: Align;
    /**
     * Maximum number of visible text lines before truncating.
     * @since 1.15
     */
    maxLines?: number;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** The color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered. */
    revealOnHover?: boolean;
}

/** `ui.spacer` props. */
interface UiSpacerProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
}

/** `ui.divider` props. */
interface UiDividerProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A vertical rule. Defaults to horizontal. */
    vertical?: boolean;
    /** Defaults to `border-weak`. */
    color?: Color;
}

/** `ui.icon` props. */
interface UiIconProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Width and height in points. Defaults to 16. */
    size?: number;
    /** Defaults to `icon-base`. */
    color?: Color;
    /** A status color, instead of `color`. */
    tone?: Tone;
    /** The color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered. */
    revealOnHover?: boolean;
    /**
     * Continuously rotates the icon at 30 fps (`AnimRate::DEFAULT_ICON_FPS`), pausing under reduced motion unless `essential` is true.
     * @since 1.22
     */
    spin?: boolean;
    /**
     * When true alongside `spin`, keeps spinning when reduced motion is enabled.
     * @since 1.22
     */
    essential?: boolean;
}

/** `ui.image` props. Give it a size (`w`, `h`); without one it takes the image's own size in points once it has loaded. Inside a `view.Memo`, put `Images.State(image).status` in the memo's version, so the memo rebuilds as the image lands or fails. */
interface UiImageProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The image, from the `Images` service or an `Async` render. */
    image?: ImageId;
    /** Instead of `image`: the source `Images.Load` takes (a URL, a server path, a data URL or a file of the plugin's folder). */
    src?: string;
    /** How it fills its box. */
    fit?: ImageFit;
    /** Corner radius. */
    radius?: number;
    /** The fill under the image: shown while it loads and through its transparent pixels. */
    placeholder?: Color;
    /** Accepted for compatibility. Loaded images appear immediately. */
    fadeIn?: boolean;
    /** A press opens it in the app's image viewer, which grows it out of its place, with zoom; Escape flies it back. Give it a `label`: the viewer's name for it. */
    preview?: boolean;
}

/** `ui.video` props. Give it a size and either `video` (from `Video.Open`) or `src`. */
interface UiVideoProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * A video handle opened with `Video.Open`.
     * @since 1.14
     */
    video?: VideoId;
    /** A video source: `https:` or `http:` URL, server path (`/api/...`), plugin-relative file, or workspace file. */
    src?: string;
    /**
     * Desired playback state (defaults to true for inline `src` clips).
     * @since 1.14
     */
    playing?: boolean;
    /**
     * Whether audio is muted (defaults to true for inline `src` clips).
     * @since 1.14
     */
    muted?: boolean;
    /**
     * Whether playback loops at the end (defaults to true for inline `src` clips).
     * @since 1.14
     */
    loop?: boolean;
    /**
     * Audio gain in `[0, 1]`.
     * @since 1.14
     */
    volume?: number;
    /** How it fills its box: `contain` letterboxes it, `cover` crops it. */
    fit?: ImageFit;
    /** Corner radius. */
    radius?: number;
    /**
     * Draws native playback controls (play/pause, time, scrub bar, mute) over the video.
     * @since 1.14
     */
    controls?: boolean;
    /**
     * Optional poster image source (`Images.Load`) shown until the video renders or if it fails.
     * @since 1.14
     */
    poster?: string;
}

/** Pointer event delivered by `ui.surface` (`onPointerDown`, `onPointerMove`, `onPointerUp`). */
interface SurfacePointerEvent {
    /** `pointer-down`, `pointer-move`, or `pointer-up`. */
    kind: UiEventKind;
    /** Pointer x in logical element points. */
    x: number;
    /** Pointer y in logical element points. */
    y: number;
    /** Normalized horizontal coordinate in `[0, 1]` within the fitted image content rect. */
    nx: number;
    /** Normalized vertical coordinate in `[0, 1]` within the fitted image content rect. */
    ny: number;
    /** True when the point falls inside the fitted image content rect (false in letterbox margins). */
    inside: boolean;
    /** Surface width in logical points. */
    width: number;
    /** Surface height in logical points. */
    height: number;
    /** Button name (`left`, `right`, `middle`, `back`, `forward`, `other`, `none`). */
    button: string;
    /** Bitmask of pressed buttons (1=left, 2=right, 4=middle, 8=back, 16=forward, 32=other). */
    buttons: number;
    /** Shift was held. */
    shift: boolean;
    /** Control was held. */
    ctrl: boolean;
    /** Alt (Option) was held. */
    alt: boolean;
    /** Meta (Command on macOS, Super/Win elsewhere) was held. */
    meta: boolean;
    /** The platform's primary shortcut modifier (Cmd on macOS, Ctrl elsewhere) was held. */
    mod: boolean;
}

/** Wheel or trackpad scroll event delivered by `ui.surface` (`onScroll`). */
interface SurfaceScrollEvent {
    /** `scroll`. */
    kind: UiEventKind;
    /** Pointer x in logical element points. */
    x: number;
    /** Pointer y in logical element points. */
    y: number;
    /** Normalized horizontal coordinate in `[0, 1]` within the fitted image content rect. */
    nx: number;
    /** Normalized vertical coordinate in `[0, 1]` within the fitted image content rect. */
    ny: number;
    /** True when the point falls inside the fitted image content rect. */
    inside: boolean;
    /** Surface width in logical points. */
    width: number;
    /** Surface height in logical points. */
    height: number;
    /** Horizontal scroll delta in logical points. */
    dx: number;
    /** Vertical scroll delta in logical points. */
    dy: number;
    /** True for trackpad/pixel-precise scroll deltas. */
    precise: boolean;
    /** Shift was held. */
    shift: boolean;
    /** Control was held. */
    ctrl: boolean;
    /** Alt (Option) was held. */
    alt: boolean;
    /** Meta (Command on macOS, Super/Win elsewhere) was held. */
    meta: boolean;
    /** The platform's primary shortcut modifier (Cmd on macOS, Ctrl elsewhere) was held. */
    mod: boolean;
}

/** Keyboard event delivered by `ui.surface` (`onKeyDown`, `onKeyUp`). */
interface SurfaceKeyEvent {
    /** `key-down` or `key-up`. */
    kind: UiEventKind;
    /** Logical key name (e.g. `Enter`, `ArrowUp`, `Escape`, `a`, ` `). */
    key: string;
    /** Inserted text for printable keys, if any. */
    text?: string;
    /** Shift was held. */
    shift: boolean;
    /** Control was held. */
    ctrl: boolean;
    /** Alt (Option) was held. */
    alt: boolean;
    /** Meta (Command on macOS, Super/Win elsewhere) was held. */
    meta: boolean;
    /** The platform's primary shortcut modifier (Cmd on macOS, Ctrl elsewhere) was held. */
    mod: boolean;
}

/** Stroke line cap style for `ui.canvas`. */
type CanvasCap = "butt" | "round" | "square";

/** Stroke line join style for `ui.canvas`. */
type CanvasJoin = "miter" | "round" | "bevel";

/** Path fill rule for `ui.canvas`. */
type CanvasFillRule = "nonzero" | "evenodd";

/** One color stop in a `CanvasGradient`. */
interface CanvasGradientStop {
    /** Normalized stop position in `0..=1`. */
    offset: number;
    /** Stop color token or hex. */
    color: Color;
}

/** Linear or radial gradient fill for `ui.canvas` shapes. */
interface CanvasGradient {
    /** Gradient geometry. */
    kind: "linear" | "radial";
    /** Linear start `[x, y]`. */
    from?: number[];
    /** Linear end `[x, y]`. */
    to?: number[];
    /** CSS-angled linear gradient in radians (overrides `from`/`to`). */
    angle?: number;
    /** Radial center `[x, y]`. */
    center?: number[];
    /** Radial radius. */
    radius?: number;
    /** Ordered gradient stops (up to 32). */
    stops: CanvasGradientStop[];
}

/** One declarative vector draw command in `UiCanvasProps.shapes`. */
interface CanvasOp {
    /** Primitive kind. */
    kind: "line" | "polyline" | "polygon" | "rect" | "circle" | "arc" | "path";
    /** `line`: start `[x, y]`. */
    from?: number[];
    /** `line`: end `[x, y]`. */
    to?: number[];
    /** `polyline`/`polygon`: `[x, y][]` vertices. */
    points?: number[][];
    /** `polyline`: close last vertex to first. */
    closed?: boolean;
    /** `rect`: `[x, y, width, height]`. */
    rect?: number[];
    /** `rect` corner radius (or 4-tuple) or `circle`/`arc` radius. */
    radius?: number | number[];
    /** `circle`/`arc`: center `[x, y]`. */
    center?: number[];
    /** `arc`: start angle in radians. */
    startAngle?: number;
    /** `arc`: end angle in radians. */
    endAngle?: number;
    /** `path`: SVG path data string (capped at 32 KiB). */
    d?: string;
    /** Fill color. */
    fill?: Color;
    /** `path` fill rule. */
    fillRule?: CanvasFillRule;
    /** Gradient fill (takes precedence over `fill`). */
    gradient?: CanvasGradient;
    /** `line`/`polyline` stroke color. */
    color?: Color;
    /** `line`/`polyline` stroke width. */
    width?: number;
    /** `polygon`/`rect`/`circle`/`arc`/`path` stroke color. */
    stroke?: Color;
    /** Stroke width for filled primitives. */
    strokeWidth?: number;
    /** Stroke line cap. */
    cap?: CanvasCap;
    /** Stroke line join. */
    join?: CanvasJoin;
    /** Miter limit for `miter` joins. */
    miterLimit?: number;
    /** Dash pattern array (up to 32 entries). */
    dash?: number[];
    /** Dash pattern phase offset. */
    dashOffset?: number;
}

/** Auxiliary texture binding for `ui.shader` or `Shaders.SetWindowShader` (`t_tex0`..`t_tex3`). */
interface ShaderTextureRef {
    /** Image handle id owned by this plugin (from `Images`). */
    image: ImageId | string;
    /** How the texture is fitted into the element's rectangle. */
    fit?: ShaderTextureFit;
}

/** Configuration passed to `Shaders.SetWindowShader`. */
interface WindowShaderSpec {
    /**
     * Shader id returned by `Shaders.Create` or `Shaders.Load` (must belong to this plugin).
     * @since 1.22
     */
    shader: string;
    /**
     * Up to 64 static float parameters packed into `u_rune.params` (`rune_param(k)`). Non-finite values become `0`.
     * @since 1.22
     */
    uniforms?: number[];
    /**
     * Live uniform block id from `Shaders.Uniforms` (takes precedence over `uniforms` for zero-rebuild GPU updates).
     * @since 1.22
     */
    uniformId?: string;
    /**
     * Up to 4 auxiliary `Images` handles bound to `t_tex0`..`t_tex3`.
     * @since 1.22
     */
    textures?: (ImageId | string | ShaderTextureRef)[];
    /**
     * Enable the runtime animation clock (`u_rune.time`). Defaults to `false` so static shaders let the window go idle.
     * @since 1.22
     */
    clock?: boolean;
    /**
     * Display mode while compiling (`"unshaded"` default or `"hidden"`).
     * @since 1.22
     */
    pending?: ShaderPending;
    /**
     * Priority when multiple plugins target the same region. Highest `order` wins.
     * @since 1.22
     */
    order?: number;
}

/** Composable sRGB color-matrix filter (zero offscreen layer; works on desktop and `wasm32`). */
interface ColorFilterSpec {
    /**
     * Grayscale amount in `0..=1`.
     * @since 1.22
     */
    grayscale?: number;
    /**
     * Sepia amount in `0..=1`.
     * @since 1.22
     */
    sepia?: number;
    /**
     * Saturation multiplier (`1` = unchanged, `>= 0`).
     * @since 1.22
     */
    saturate?: number;
    /**
     * Contrast multiplier (`1` = unchanged, `>= 0`).
     * @since 1.22
     */
    contrast?: number;
    /**
     * Brightness multiplier (`1` = unchanged, `>= 0`).
     * @since 1.22
     */
    brightness?: number;
    /**
     * Inversion amount in `0..=1`.
     * @since 1.22
     */
    invert?: number;
    /**
     * Hue rotation angle in degrees.
     * @since 1.22
     */
    hueRotate?: number;
    /**
     * Opacity multiplier in `0..=1`.
     * @since 1.22
     */
    opacity?: number;
    /**
     * Raw 20-element 4x5 row-major sRGB color matrix (must contain exactly 20 finite numbers; applied after named adjustments).
     * @since 1.22
     */
    matrix?: number[];
}

/** `ui.shader` props: wraps children in a custom WGSL fragment shader (desktop, requires `shaders`) and/or a `ColorMatrix` filter (desktop and `wasm32`). */
interface UiShaderProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /** Draws the `surface-selected` fill and reports the selected state to assistive technology. */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Runs when a scrollable container (`scrollY` / `scrollX`) scrolls.
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
    /**
     * Shader id owned by this plugin (from `Shaders.Create` or `Shaders.Load`). Requires `shaders` capability; ignored on `wasm32`.
     * @since 1.22
     */
    shader?: string;
    /**
     * Up to 64 static float parameters packed into `u_rune.params`.
     * @since 1.22
     */
    uniforms?: number[];
    /**
     * Live uniform block id from `Shaders.Uniforms` (takes precedence over `uniforms`).
     * @since 1.22
     */
    uniformId?: string;
    /**
     * Up to 4 auxiliary `Images` handles bound to `t_tex0`..`t_tex3`.
     * @since 1.22
     */
    textures?: (ImageId | string | ShaderTextureRef)[];
    /**
     * Enable `u_rune.time`. Defaults to `false`.
     * @since 1.22
     */
    clock?: boolean;
    /**
     * Fallback while compiling (`"unshaded"` or `"hidden"`).
     * @since 1.22
     */
    pending?: ShaderPending;
    /**
     * Optional `ColorMatrix` filter applied on both desktop and `wasm32` without requiring `shaders`.
     * @since 1.22
     */
    filter?: ColorFilterSpec;
}

/** `ui.canvas` props: GPU 2D vector canvas backed by `rune::shape::Shape`. */
interface UiCanvasProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /** Draws the `surface-selected` fill and reports the selected state to assistive technology. */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Fires on wheel scroll with `{ x, y, nx, ny, inside, dx, dy, precise, ... }`.
     * @since 1.22
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
    /**
     * Logical coordinate space `[width, height]` scaled to the element bounds.
     * @since 1.22
     */
    viewBox?: number[];
    /**
     * Declarative vector draw commands (capped at 2,048 ops and a 16,384-unit estimated complexity budget; paths cost `max(8, d.len / 8)` and arcs cost 32 units).
     * @since 1.22
     */
    shapes?: CanvasOp[];
    /**
     * Disable polygon/path edge antialiasing when true.
     * @since 1.22
     */
    crisp?: boolean;
    /**
     * Fires on pointer press with normalized `{ x, y, nx, ny, inside, button, buttons, shift, ctrl, alt, meta, mod }`.
     * @since 1.22
     */
    onPointerDown?: UiHandler;
    /**
     * Fires on pointer move with normalized coordinates.
     * @since 1.22
     */
    onPointerMove?: UiHandler;
    /**
     * Fires on pointer release with normalized coordinates.
     * @since 1.22
     */
    onPointerUp?: UiHandler;
}

/** `ui.surface` props: an interactive GPU media/framebuffer surface for live `Images.UpdateRgba` streams, simulators, VNC clients, and custom canvases. */
interface UiSurfaceProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * An image or live surface ID from `Images` (`CreateSurface`, `FromRgba`, `Load`).
     * @since 1.14
     */
    image?: ImageId;
    /**
     * Instead of `image`: a source loaded via `Images.Load`.
     * @since 1.14
     */
    src?: string;
    /**
     * How the surface fills its box: `contain`, `cover`, or `fill`.
     * @since 1.14
     */
    fit?: ImageFit;
    /**
     * Corner radius.
     * @since 1.14
     */
    radius?: number;
    /**
     * Background fill shown while empty or through transparent pixels.
     * @since 1.14
     */
    placeholder?: Color;
    /**
     * Allows the surface to take keyboard focus (also enabled automatically when `onKeyDown` or `onKeyUp` is set).
     * @since 1.14
     */
    focusable?: boolean;
    /**
     * Runs when a pointer button goes down on the surface.
     * @since 1.14
     */
    onPointerDown?: UiHandler | ((event: SurfacePointerEvent) => void);
    /**
     * Runs when the pointer moves over or drags across the surface.
     * @since 1.14
     */
    onPointerMove?: UiHandler | ((event: SurfacePointerEvent) => void);
    /**
     * Runs when a pointer button is released after pressing the surface.
     * @since 1.14
     */
    onPointerUp?: UiHandler | ((event: SurfacePointerEvent) => void);
    /**
     * Runs on wheel or trackpad scroll over the surface.
     * @since 1.14
     */
    onScroll?: UiHandler | ((event: SurfaceScrollEvent) => void);
    /**
     * Runs on key press while the surface has keyboard focus.
     * @since 1.14
     */
    onKeyDown?: UiHandler | ((event: SurfaceKeyEvent) => void);
    /**
     * Runs on key release while the surface has keyboard focus.
     * @since 1.14
     */
    onKeyUp?: UiHandler | ((event: SurfaceKeyEvent) => void);
    /**
     * When true and the surface holds focus, delivers `Tab`, `Escape`, and `Mod+<key>` (except OS quit shortcuts `Cmd/Ctrl+Q` and `Alt+F4`) to `onKeyDown`/`onKeyUp`.
     * @since 1.22
     */
    captureKeys?: boolean;
}

/** `ui.metric` props: a number shown as text. */
interface UiMetricProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The number the text stands for. Hosts that animate compare it with the last value. */
    value: number;
    /** What it reads, such as `"12.4K"`. */
    text: string;
    /** Tabular figures. Defaults to true. */
    tabular?: boolean;
    /** Animates changed digits where the host can. Defaults to true. Other hosts show the text. */
    animate?: boolean;
    /** Font size in points. */
    size?: number;
    /** Weight. */
    weight?: FontWeight;
    /** Line height in points. */
    lineHeight?: number;
    /** Letter spacing in points. */
    tracking?: number;
    /** Color. */
    color?: Color;
}

/** `ui.button` props: the app's own button. */
interface UiButtonProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The visible label. Also the accessible name unless `label` is set. */
    text?: string;
    /** A leading icon. */
    icon?: IconName;
    /** The look. */
    variant?: ButtonVariant;
    /** The size. */
    size?: ControlSize;
    /** Takes no presses. */
    disabled?: boolean;
    /** Shows the app's loader and takes no presses. */
    loading?: boolean;
    /** A toggle button's pressed state. */
    pressed?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1. */
    menuTrigger?: boolean;
    /**
     * Takes focus as the dialog it is in opens, as HTML's `autofocus` in a dialog: a confirmation's Cancel, say. Without one the dialog focuses its first text field or Tab stop.
     * @since 1.7
     */
    autofocus?: boolean;
    /**
     * The key of the element that takes focus when this one leaves while it has focus, as a page's `element.focus()` after a view changes: a drill-in's Back hands focus to the row that opened it. That element, or its first focusable child; nothing happens when none shows.
     * @since 1.7
     */
    focusReturn?: string;
}

/** `ui.iconButton` props: a square button with an icon. Give it a `label`. */
interface UiIconButtonProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The icon. */
    icon: IconName;
    /** The look. Defaults to `ghost`. */
    variant?: ButtonVariant;
    /** The size. */
    size?: ControlSize;
    /** Takes no presses. */
    disabled?: boolean;
    /** A toggle button's pressed state. */
    pressed?: boolean;
    /**
     * A disclosure button's expanded state (`aria-expanded`), for triggers opening a non-menu popover.
     * @since 1.22
     */
    expanded?: boolean;
    /** The icon's color, instead of the variant's. */
    color?: Color;
    /** A published command id whose shortcut its tooltip shows after the `help` text, as keycaps. */
    keybind?: string;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1. */
    menuTrigger?: boolean;
    /**
     * Takes focus as the dialog it is in opens, as HTML's `autofocus` in a dialog: a confirmation's Cancel, say. Without one the dialog focuses its first text field or Tab stop.
     * @since 1.7
     */
    autofocus?: boolean;
    /**
     * The key of the element that takes focus when this one leaves while it has focus, as a page's `element.focus()` after a view changes: a drill-in's Back hands focus to the row that opened it. That element, or its first focusable child; nothing happens when none shows.
     * @since 1.7
     */
    focusReturn?: string;
}

/** `ui.switch` props: the app's own switch. */
interface UiSwitchProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** On. */
    checked: boolean;
    /** Cannot change. */
    disabled?: boolean;
    /** Runs with the new state in `event.checked`. */
    onChange?: UiHandler;
}

/** `ui.checkbox` props: Desktop's compact checkbox (`Checkbox appearance="compact"`) with its label. */
interface UiCheckboxProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The label, beside the box. */
    text: string;
    /** A line under the label. */
    description?: string;
    /** Ticked. */
    checked: boolean;
    /**
     * Some of what it stands for is ticked: the box shows a dash, as Desktop's `indeterminate`. A press still reports the opposite of `checked`.
     * @since 1.11
     */
    indeterminate?: boolean;
    /** The background the box sits on: `base` (the default) or `layer-1`, as Desktop's `surface`; an unticked box takes its fill. */
    surface?: "base" | "layer-1";
    /**
     * Draws only the checkbox box visually with no role, focus or click handler, for use inside an `option` row (Desktop's `Checkbox presentation`).
     * @since 1.12
     */
    presentation?: boolean;
    /** Cannot change; drawn at half opacity. */
    disabled?: boolean;
    /** Runs with the new state in `event.checked`. */
    onChange?: UiHandler;
}

/** `ui.radio` props: a radio row with its label and description. */
interface UiRadioProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The row's label. */
    text: string;
    /** A line under the label. */
    description?: string;
    /** Selected. */
    checked: boolean;
    /** Colors the description, as a status line. */
    tone?: Tone;
    /** The label's line height: 20 by default, as Desktop's radio label; 16 for a list row whose label sets its own. */
    lineHeight?: number;
    /** Cannot change. */
    disabled?: boolean;
    /** Runs as the user picks the row. */
    onChange?: UiHandler;
}

/** `ui.field` props: the app's own text field over an `Editor`. */
interface UiFieldProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The field's content, from `ctx.CreateEditor`. */
    editor: Editor;
    /** Shows while the field is empty. */
    placeholder?: string;
    /** The size. */
    size?: ControlSize;
    /** Drawn as invalid. */
    invalid?: boolean;
    /** Hides the text, for a password. */
    secure?: boolean;
    /** Takes no typing. */
    disabled?: boolean;
    /** Takes no typing but looks as usual, such as while what was typed is sent. */
    readOnly?: boolean;
    /** Grows to more lines. Enter inserts a line break; Mod+Enter submits. */
    multiline?: boolean;
    /**
     * Uses the monospace code font.
     * @since 1.14
     */
    mono?: boolean;
    /**
     * Shows a synchronized line-number gutter beside a multiline code field.
     * @since 1.14
     */
    lineNumbers?: boolean;
    /** The look. Defaults to `default`. */
    variant?: FieldVariant;
    /**
     * An icon in the box before the text, as Desktop's `TextInput` `leadingIcon`: a search field's magnifying glass. The `default` variant only.
     * @since 1.7
     */
    icon?: IconName;
    /**
     * A Clear button at the box's end that empties the field, as Desktop's `TextInput` `showClearButton`: set it while the field has text. The `default` variant only.
     * @since 1.7
     */
    clearable?: boolean;
    /**
     * The key of the element Down moves the keyboard to from this field, or that element's first focusable control: a list under its search field, as official's site chooser does. The `default` variant only.
     * @since 1.7
     */
    focusDown?: string;
    /** Keys or modifier chords the field hands to its editor's `KeyPressed` instead of handling them (e.g. `ArrowUp`, `ArrowDown`, `Escape`, `Tab`, `Shift+Tab`, `Mod+Enter`, `Ctrl+Enter`, `Alt+Enter`, `Mod+S`). */
    keys?: string[];
    /** Runs on Enter with the text in `event.text`. */
    onSubmit?: UiHandler;
    /**
     * Runs when pasting into the focused field, delivering `{ hasImage, text? }` without blocking default text insertion. Not wired on the native-window `filter` variant.
     * @since 1.22
     */
    onPaste?: UiHandler;
}

/** One item of `ui.segmented`. */
interface UiSegmentedItem {
    /** What `onChange` receives. */
    id: string;
    /** Its optional icon. */
    icon?: IconName;
    /** Its label, accessible name, and tooltip. */
    label: string;
    /** Its element's key. Defaults to `id`. */
    key?: string;
}

/** `ui.listbox` props: a listbox container (`role="listbox"`) holding `ui.option` rows. */
interface UiListboxProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /** Draws the `surface-selected` fill and reports the selected state to assistive technology. */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Runs when a scrollable container (`scrollY` / `scrollX`) scrolls.
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
    /** Stack direction: `"col"` (default), `"row"` or `"box"`. */
    direction?: UiDirection;
    /** Per-side border widths in points: `{ top, right, bottom, left }`. Overrides `borderWidth`. */
    borderSides?: number[];
    /**
     * The key of the element that takes focus when this frame leaves while focus is on it or inside it: one view of a popover handing focus to the control that leads back to it. That element, or its first focusable child; nothing happens when none shows.
     * @since 1.7
     */
    focusReturn?: string;
    /**
     * One Tab stop for the focusable controls inside, which the arrow keys move between, as a roving `tabindex` does: Up and Down with `role` `list`, `listbox`, `menu` or `tree`, Left and Right as well otherwise. Home and End go to the ends; a `list` or `tree` stops at its ends, the others wrap. In a `list`, `listbox`, `menu`, `tree` or `tablist`, typing moves to the first control whose label starts with it. Space presses the focused control, and in a list Return does too.
     * @since 1.7
     */
    focusGroup?: boolean;
    /**
     * Keys or modifier chords `onKey` takes while focus is on the frame or inside it, outside a text field: unmodified keys (`Enter`, `Escape`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End`, `PageUp`, `PageDown`, `Delete`, `Backspace`) or modified chords (`alt+ArrowUp`, `shift+ArrowLeft`, `mod+Enter`, etc.). A key it takes does nothing else there.
     * @since 1.7
     */
    keys?: string[];
    /**
     * Runs as a key or chord `keys` names is pressed, with its name in `event.keyName`.
     * @since 1.7
     */
    onKey?: UiHandler;
    /**
     * Runs on secondary click (right-click) with window coordinates `{ x, y }`.
     * @since 1.15
     */
    onContextMenu?: UiHandler;
    /**
     * Pins this frame to the top of its scroll viewport at the given point inset. Applies an opaque `bg-base` fill when `bg` is omitted.
     * @since 1.22
     */
    stickyTop?: number;
    /**
     * Native desktop only: runs when external files are dropped onto this frame, delivering `{ paths, x, y }`.
     * @since 1.22
     */
    onFileDrop?: UiHandler;
    /**
     * Runs after the frame is first drawn and whenever it moves or changes size, with `{ x, y, width, height }` in logical window points, border and padding included. Runs at most once per redraw, never for an unchanged rect, and stops when the frame leaves. Scrolling moves a frame, so compare `width` and `height` before redrawing if only the size matters. Needs a `key` unique in the surface.
     * @since 1.24
     */
    onLayout?: UiHandler;
}

/** `ui.option` props: one selectable option row (`role="option"`) inside a `ui.listbox`. */
interface UiOptionProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Space between children. */
    gap?: number;
    /** How children sit across the axis. */
    align?: UiAlign;
    /** How children sit along the axis. */
    justify?: UiJustify;
    /** Centers children on both axes. */
    center?: boolean;
    /** Children wrap onto more lines. */
    wrap?: boolean;
    /**
     * Divides children into `cols` equal-width columns.
     * @since 1.15
     */
    cols?: number;
    /**
     * Positive width-to-height aspect ratio.
     * @since 1.15
     */
    aspect?: number;
    /** Background. */
    fill?: Color;
    /**
     * Gradient color stops (2 to 16 colors, spread evenly).
     * @since 1.15
     */
    gradient?: Color[];
    /**
     * Linear gradient angle in CSS degrees (`0` bottom-to-top, `90` left-to-right, `180` top-to-bottom).
     * @since 1.15
     */
    angle?: number;
    /**
     * Radial gradient radius in logical points (switches `gradient` from linear to radial).
     * @since 1.15
     */
    radial?: number;
    /**
     * Radial gradient center x in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cx?: number;
    /**
     * Radial gradient center y in normalized coordinates (`0` to `1`, defaults to `0.5`).
     * @since 1.15
     */
    cy?: number;
    /** Background under the pointer. */
    hover?: Color;
    /** Background while pressed. */
    press?: Color;
    /**
     * Whether this option is selected (`aria-selected`).
     * @since 1.12
     */
    selected?: boolean;
    /** Border color. */
    border?: Color;
    /** Border width. Defaults to 1 when `border` is set. */
    borderWidth?: number;
    /**
     * Outline color drawn outside the border without taking layout space.
     * @since 1.15
     */
    outline?: Color;
    /**
     * Outline width in logical points. Defaults to 1 when `outline` is set.
     * @since 1.15
     */
    outlineWidth?: number;
    /** Corner radius. */
    radius?: number;
    /** Per-corner radii: top-left, top-right, bottom-right, bottom-left. */
    corners?: number[];
    /** A shadow from the app's elevation scale. */
    shadow?: Elevation;
    /**
     * Raises the element above siblings during paint.
     * @since 1.15
     */
    raise?: boolean;
    /** Clips children to the box (`true` for soft clip, or a non-negative corner radius in logical points). */
    clip?: boolean | number;
    /** Scrolls vertical overflow. */
    scrollY?: boolean;
    /** Scrolls horizontal overflow. */
    scrollX?: boolean;
    /** With `scrollY`: stays scrolled to the bottom as content grows, as a log or a chat does, until the reader scrolls up. */
    stickBottom?: boolean;
    /**
     * Locks touch drag scrolling to `"x"` or `"y"`.
     * @since 1.15
     */
    dragAxis?: "x" | "y";
    /** Takes keyboard focus. */
    focusable?: boolean;
    /** Takes no presses. */
    disabled?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
    /** Its `onPress` opens a menu, as Kobalte's `Menu.Trigger` does: a mouse runs it as the button goes down, and that press's release runs nothing. A key, a screen reader's Invoke or a tap run it on the click. Contract 1.1; a 1.0 host ignores it with one warning and opens on the click. */
    menuTrigger?: boolean;
    /** Runs on a middle click, as a browser's `auxclick`: a tab closes, a row opens in the background. A `middle-press` event, with the modifier keys. */
    onMiddlePress?: UiHandler;
    /** Runs as the pointer enters and leaves. */
    onHover?: UiHandler;
    /**
     * Runs when a scrollable container (`scrollY` / `scrollX`) scrolls.
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * Runs during pointer drag gestures (`phase`, `dx`, `dy`).
     * @since 1.15
     */
    onDrag?: UiHandler;
    /**
     * Runs when an inline link inside `ui.rich` is activated (`event.href`).
     * @since 1.15
     */
    onLink?: UiHandler;
    /** How hover and press fills change: `"default"`, `"instant"`, or a duration in seconds (`0` to `60`). */
    hoverTransition?: HoverTransition | number;
    /** Starts a hover group: descendants with `hoverGroupColor` or `revealOnHover` react while this box is hovered. */
    hoverGroup?: boolean;
    /** The text or icon color while the nearest hover group is hovered. */
    hoverGroupColor?: Color;
    /** Shows only while the nearest hover group is hovered or focused. */
    revealOnHover?: boolean;
    /**
     * Uniform non-negative visual scale factor.
     * @since 1.15
     */
    scale?: number;
    /**
     * Visual rotation in degrees.
     * @since 1.15
     */
    rotate?: number;
    /**
     * Transform origin in normalized coordinates (defaults to `{ x: 0.5, y: 0.5 }`).
     * @since 1.15
     */
    origin?: UiPoint;
    /**
     * Visual translation offset in logical points (`{ x, y }`).
     * @since 1.15
     */
    offset?: UiPoint;
    /**
     * Positive uniform scale factor while pressed.
     * @since 1.15
     */
    pressScale?: number;
    /**
     * Visual translation offset in logical points while pressed (`{ x, y }`).
     * @since 1.15
     */
    pressOffset?: UiPoint;
    /**
     * Spring bounce for `scale` changes: `true` for the default bouncy spring, or a number in `[0, 1)`.
     * @since 1.15
     */
    bounce?: boolean | number;
    /**
     * Continuous animation loop: `"spin:<s>"`, `"slide:<s>:<dx>:<dy>"`, or `"blink:<s>:<low>"`.
     * @since 1.15
     */
    loop?: string;
    /**
     * Presence enter transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    enter?: string;
    /**
     * Presence exit transition parts separated by spaces (`fade`, `scale`, `blur`, `slide-up`, `slide-down`, `slide-left`, `slide-right`, `spring:<secs>[:<bounce>]`, or `none`).
     * @since 1.15
     */
    exit?: string;
    /**
     * Animates layout bounds changes (suppressed under reduced motion).
     * @since 1.15
     */
    layout?: boolean;
    /**
     * Matched-geometry transition identifier shared across states.
     * @since 1.15
     */
    matched?: string;
    /**
     * Crops the element during a matched-geometry transition.
     * @since 1.15
     */
    matchedCrop?: boolean;
    /** The default text and icon color for descendants. */
    color?: Color;
    /** Stack direction: `"col"` (default), `"row"` or `"box"`. */
    direction?: UiDirection;
    /** Per-side border widths in points: `{ top, right, bottom, left }`. Overrides `borderWidth`. */
    borderSides?: number[];
    /**
     * The key of the element that takes focus when this frame leaves while focus is on it or inside it: one view of a popover handing focus to the control that leads back to it. That element, or its first focusable child; nothing happens when none shows.
     * @since 1.7
     */
    focusReturn?: string;
    /**
     * One Tab stop for the focusable controls inside, which the arrow keys move between, as a roving `tabindex` does: Up and Down with `role` `list`, `listbox`, `menu` or `tree`, Left and Right as well otherwise. Home and End go to the ends; a `list` or `tree` stops at its ends, the others wrap. In a `list`, `listbox`, `menu`, `tree` or `tablist`, typing moves to the first control whose label starts with it. Space presses the focused control, and in a list Return does too.
     * @since 1.7
     */
    focusGroup?: boolean;
    /**
     * Keys or modifier chords `onKey` takes while focus is on the frame or inside it, outside a text field: unmodified keys (`Enter`, `Escape`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End`, `PageUp`, `PageDown`, `Delete`, `Backspace`) or modified chords (`alt+ArrowUp`, `shift+ArrowLeft`, `mod+Enter`, etc.). A key it takes does nothing else there.
     * @since 1.7
     */
    keys?: string[];
    /**
     * Runs as a key or chord `keys` names is pressed, with its name in `event.keyName`.
     * @since 1.7
     */
    onKey?: UiHandler;
    /**
     * Runs on secondary click (right-click) with window coordinates `{ x, y }`.
     * @since 1.15
     */
    onContextMenu?: UiHandler;
    /**
     * Pins this frame to the top of its scroll viewport at the given point inset. Applies an opaque `bg-base` fill when `bg` is omitted.
     * @since 1.22
     */
    stickyTop?: number;
    /**
     * Native desktop only: runs when external files are dropped onto this frame, delivering `{ paths, x, y }`.
     * @since 1.22
     */
    onFileDrop?: UiHandler;
    /**
     * Runs after the frame is first drawn and whenever it moves or changes size, with `{ x, y, width, height }` in logical window points, border and padding included. Runs at most once per redraw, never for an unchanged rect, and stops when the frame leaves. Scrolling moves a frame, so compare `width` and `height` before redrawing if only the size matters. Needs a `key` unique in the surface.
     * @since 1.24
     */
    onLayout?: UiHandler;
}

/** One option of `ui.select`. */
interface UiSelectOption {
    /** What `onChange` receives in `event.value`. */
    value: string;
    /** The option's visible text. */
    label: string;
}

/** `ui.select` props: Desktop's `Select` dropdown control (`select-v2`). Desktop's plugin API calls it `Select`. */
interface UiSelectProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The selected option's `value`. */
    value?: string;
    /** Text shown when no option matches `value`. */
    placeholder?: string;
    /** The options, in order. */
    options: UiSelectOption[];
    /** Cannot open; drawn at half opacity. */
    disabled?: boolean;
    /** Runs when an option is picked, with its value in `event.value`. */
    onChange?: UiHandler;
}

/** `ui.segmented` props: the app's segmented control of icon items. */
interface UiSegmentedProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Its items, in order. */
    items: UiSegmentedItem[];
    /** The picked item's id. */
    value: string;
    /** Runs as the user picks another, with its id in `event.value`. */
    onChange?: UiHandler;
    /**
     * When true, displays each item's `label` beside its optional icon instead of icon-only buttons.
     * @since 1.22
     */
    showLabels?: boolean;
}

/** `ui.loader` props: the app's spinner. */
interface UiLoaderProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Width and height in points. Defaults to 16. */
    size?: number;
}

/** `ui.serverIndicator` props: a server's health as Settings > Servers shows it (Desktop's `ServerRow.Indicator`). */
interface UiServerIndicatorProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Its latest health check: a green dot once it answered, red when it didn't, a faint one when unknown. */
    health?: ServerHealth;
    /** It waits for the user to sign in: a lock. */
    auth?: boolean;
    /** It is starting or connecting: a spinner. */
    connecting?: boolean;
}

/** `ui.pill` props: a status capsule like the composer's pills. */
interface UiPillProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The capsule's label. */
    text: string;
    /** A leading icon. */
    icon?: IconName;
    /** Colors the icon. */
    tone?: Tone;
    /** Shows the capsule pressed. */
    pressed?: boolean;
    /** Runs on a press. */
    onPress?: UiHandler;
}

/** `ui.keybind` props: a shortcut chip. */
interface UiKeybindProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A published command id. The chip shows the user's current binding. */
    command?: string;
    /** A literal binding, such as `"mod+shift+t"`, when there is no command. */
    keys?: string;
}

/** `ui.settingsRow` props: one settings row, as the app's own. */
interface UiSettingsRowProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The row's search id: settings search scrolls to it. */
    id: string;
    /** The row's title. */
    title: string;
    /** A line under the title. */
    description?: string;
}

/** `ui.settingsList` props: a card of settings rows split by hairlines. */
interface UiSettingsListProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A section title above the card. */
    title?: string;
    /** Desktop's catalog list (`data-variant="catalog"`): rows 16 in from the card's sides, for lists of entries rather than controls. */
    catalog?: boolean;
}

/** `ui.flyoutRow` props: a popover row that opens a nested popover beside it. The host owns placement, hover intent and dismissal. */
interface UiFlyoutRowProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The row's label. */
    text: string;
    /** A leading icon. */
    icon?: IconName;
    /** Muted text at the row's end, such as a count. */
    detail?: string;
    /** The id of this plugin's popover the row opens. */
    popover: string;
    /** Passed to the nested popover's render as `props.data`. */
    props?: Record<string, any>;
    /** Shows a danger dot before the detail: something in the nested list failed. */
    alert?: boolean;
    /** The side of the row the nested popover opens on. Defaults to `right`; a popover at the window's right edge opens its rows' lists on the `left`. */
    side?: Side;
    /** Corner radius of the row's hover and open fill. Defaults to 4. */
    radius?: number;
}

/** `ui.badge` props: Desktop's compact badge, a short muted label in a 16-point tag. Desktop's plugin API calls it `Badge`. */
interface UiBadgeProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Its label, on one line; cut short where it has no room. */
    text: string;
    /**
     * Semantic visual tone.
     * @since 1.22
     */
    variant?: "neutral" | "accent" | "subtle" | "warning" | "danger" | "success";
    /**
     * Optional leading icon.
     * @since 1.22
     */
    icon?: IconName;
    /**
     * Render label in the monospace font.
     * @since 1.22
     */
    mono?: boolean;
    /**
     * Use standard (non-compact) badge sizing.
     * @since 1.22
     */
    standard?: boolean;
    /**
     * Use high-contrast badge styling.
     * @since 1.22
     */
    highContrast?: boolean;
}

/** `ui.progressBar` props: themed linear progress track. */
interface UiProgressBarProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /**
     * Accessible label for assistive technology.
     * @since 1.22
     */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Current progress value in `0..=max`. Omit with `indeterminate` for a sweeping indicator.
     * @since 1.22
     */
    value?: number;
    /**
     * Maximum progress value. Defaults to 100.
     * @since 1.22
     */
    max?: number;
    /**
     * Fill color tone. Defaults to `accent`.
     * @since 1.22
     */
    tone?: "accent" | "success" | "warning" | "danger" | "neutral";
    /**
     * Track height in points (2..=32). Defaults to 6.
     * @since 1.22
     */
    height?: number;
    /**
     * Continuous 30 fps sweep respecting reduced motion.
     * @since 1.22
     */
    indeterminate?: boolean;
}

/** One tab inside `ui.tabs`. */
interface UiTabItem {
    /** Tab identifier passed to `onChange`. */
    id: string;
    /** Visible tab label. */
    label: string;
    /** Optional leading icon. */
    icon?: IconName;
    /** Optional trailing badge label. */
    badge?: string;
    /** Disable selection of this tab. */
    disabled?: boolean;
}

/** `ui.tabs` props: horizontal tab bar supporting labels, icons, badges, and pill/underline styles. */
interface UiTabsProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Tabs in display order (capped at 64).
     * @since 1.22
     */
    items: UiTabItem[];
    /**
     * Active tab id.
     * @since 1.22
     */
    value: string;
    /**
     * Visual style. Defaults to `pill`.
     * @since 1.22
     */
    variant?: "pill" | "underline";
    /**
     * Tab height preset. Defaults to `normal`.
     * @since 1.22
     */
    size?: "small" | "normal";
    /**
     * Runs when another tab is chosen, with `{ value }`.
     * @since 1.22
     */
    onChange?: UiHandler;
}

/** `ui.collapsible` props: expandable disclosure section backed by `rune_kit::Collapsible`. */
interface UiCollapsibleProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Header title text.
     * @since 1.22
     */
    title: string;
    /**
     * Whether the body is expanded.
     * @since 1.22
     */
    open: boolean;
    /**
     * Optional leading header icon.
     * @since 1.22
     */
    icon?: IconName;
    /**
     * Optional trailing inline badge.
     * @since 1.22
     */
    badge?: string;
    /**
     * Disclosure chevron position.
     * @since 1.22
     */
    arrow?: "start" | "after-title" | "end";
    /**
     * Borderless transparent header style.
     * @since 1.22
     */
    ghost?: boolean;
    /**
     * Header control size.
     * @since 1.22
     */
    size?: "small" | "normal";
    /**
     * Runs when toggled, with `{ open }`.
     * @since 1.22
     */
    onToggle?: UiHandler;
}

/** `ui.slider` props: continuous or stepped range slider backed by `rune_kit::Slider`. */
interface UiSliderProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /**
     * Optional label shown with the slider.
     * @since 1.22
     */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Current numeric value.
     * @since 1.22
     */
    value: number;
    /**
     * Minimum value. Defaults to 0.
     * @since 1.22
     */
    min?: number;
    /**
     * Maximum value. Defaults to 100.
     * @since 1.22
     */
    max?: number;
    /**
     * Optional step increment.
     * @since 1.22
     */
    step?: number;
    /**
     * Show formatted tabular numeric readout beside the track.
     * @since 1.22
     */
    showValue?: boolean;
    /**
     * Disable interaction.
     * @since 1.22
     */
    disabled?: boolean;
    /**
     * Control size preset.
     * @since 1.22
     */
    size?: "small" | "normal" | "large";
    /**
     * Runs on drag or commit, with `{ numberValue, committed }`.
     * @since 1.22
     */
    onChange?: UiHandler;
}

/** Column definition for `ui.table`. */
interface UiTableColumn {
    /** Property key read from each row record. */
    key: string;
    /** Header column label. */
    title: string;
    /** Fixed points, percentage string, or `"full"`. */
    width?: UiSize;
    /** Minimum column width in points. */
    minW?: number;
    /** Horizontal text alignment. */
    align?: "start" | "center" | "end";
    /** Render cells in monospace font. */
    mono?: boolean;
    /** Allow clicking the header to fire `onSort`. */
    sortable?: boolean;
}

/** `ui.table` props: controlled themed data table with optional sticky header and row selection. Sorting is caller-owned (`onSort` requests a change; rows render in the supplied order). */
interface UiTableProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Columns in order (capped at 64).
     * @since 1.22
     */
    columns: UiTableColumn[];
    /**
     * Row records (capped at 2,000).
     * @since 1.22
     */
    rows: Record<string, any>[];
    /**
     * Field name used as each row's key. Defaults to `"id"`.
     * @since 1.22
     */
    rowKey?: string;
    /**
     * Currently sorted column key.
     * @since 1.22
     */
    sortKey?: string;
    /**
     * Current sort direction.
     * @since 1.22
     */
    sortDir?: "asc" | "desc";
    /**
     * Key of the currently highlighted row.
     * @since 1.22
     */
    selectedKey?: string;
    /**
     * Keep the header row pinned with an opaque background while scrolling.
     * @since 1.22
     */
    stickyHeader?: boolean;
    /**
     * Alternate subtle row backgrounds.
     * @since 1.22
     */
    striped?: boolean;
    /**
     * Use 26 pt compact rows instead of 32 pt.
     * @since 1.22
     */
    compact?: boolean;
    /**
     * Runs on sortable header press with `{ key, dir }`.
     * @since 1.22
     */
    onSort?: UiHandler;
    /**
     * Runs on row press with `{ key, row, index }`.
     * @since 1.22
     */
    onRowPress?: UiHandler;
}

/** One node in a `ui.tree` hierarchy. */
interface TreeNodeSpec {
    /** Unique node identifier. */
    id: string;
    /** Primary display label. */
    label: string;
    /** Optional leading icon. */
    icon?: IconName;
    /** Optional muted inline detail. */
    detail?: string;
    /** Optional trailing badge. */
    badge?: string;
    /** Nested child nodes (up to depth 32). */
    children?: TreeNodeSpec[];
    /** Show a disclosure toggle even before children are loaded. */
    expandable?: boolean;
}

/** `ui.tree` props: general-purpose controlled tree view (capped at 2,000 visible nodes). */
interface UiTreeProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Root tree nodes.
     * @since 1.22
     */
    items: TreeNodeSpec[];
    /**
     * Currently selected node id.
     * @since 1.22
     */
    selectedId?: string;
    /**
     * Expanded node ids.
     * @since 1.22
     */
    expandedIds?: string[];
    /**
     * Indentation per depth level in points. Defaults to 16.
     * @since 1.22
     */
    indent?: number;
    /**
     * Runs when a node is clicked, with `{ id }`.
     * @since 1.22
     */
    onSelect?: UiHandler;
    /**
     * Runs when a chevron is toggled, with `{ id, expanded }`.
     * @since 1.22
     */
    onToggle?: UiHandler;
}

/** One numeric data series for `ui.chart`. */
interface UiChartSeries {
    /** Series label. */
    name?: string;
    /** Ordered numeric values (capped at 2,000). */
    values: number[];
    /** Optional series color token or hex. */
    color?: Color;
}

/** `ui.chart` props: line, bar, or compact sparkline chart backed by `rune-kit`. */
interface UiChartProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Chart type.
     * @since 1.22
     */
    kind: "line" | "bar" | "sparkline";
    /**
     * Optional x-axis / bar labels.
     * @since 1.22
     */
    labels?: string[];
    /**
     * Data series (up to 16; `bar` plots the first series).
     * @since 1.22
     */
    series: UiChartSeries[];
    /**
     * Optional explicit `[min, max]` value axis range.
     * @since 1.22
     */
    range?: number[];
    /**
     * Render `bar` charts horizontally.
     * @since 1.22
     */
    horizontal?: boolean;
    /**
     * Controlled hovered data point index.
     * @since 1.22
     */
    hoveredIndex?: number;
    /**
     * Chart height in points (defaults to 180, or 28 for sparkline).
     * @since 1.22
     */
    height?: number;
    /**
     * Runs on hover change for `line` and `bar` charts with `{ index }` (`null` when cleared). Not emitted by `sparkline`.
     * @since 1.22
     */
    onHover?: UiHandler;
}

/** `ui.dialogHeader` props: the app's dialog header (`DialogHeader` with a `DialogTitleGroup`), 16 in from the frame, with its close button. Desktop's plugin API calls it `DialogHeader`. */
interface UiDialogHeaderProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The dialog's title: 15 pt, wrapping anywhere unless `wrapTitle` is false. */
    title: string;
    /** A muted line under the title. */
    description?: string;
    /**
     * A badge after the title on its line, such as a profile's name. The title then stays on one line, and each is cut short where the line has no room for both.
     * @since 1.11
     */
    badge?: string;
    /** Leaves out the close button. */
    hideClose?: boolean;
    /** The close button's accessible name. Defaults to Close. */
    closeLabel?: string;
    /**
     * Whether the title wraps across lines (breaking anywhere for long identifiers). Defaults to true; set false for short single-line dialog titles.
     * @since 1.5
     */
    wrapTitle?: boolean;
}

/** `ui.tooltip(props, [trigger, content])` props: wraps `trigger` and shows rich `UiNode` `content` in a floating tooltip surface while hovered or while `open` is true. */
interface UiTooltipProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Where the tooltip shows relative to the trigger. Defaults to `bottom` (or `helpSide` when set).
     * @since 1.14
     */
    side?: Side;
    /**
     * Alignment along that side. Defaults to `center`.
     * @since 1.14
     */
    align?: Align;
    /**
     * Distance from the trigger in points. Defaults to 6.
     * @since 1.14
     */
    gap?: number;
    /**
     * Keeps the rich tooltip open while true, regardless of pointer hover.
     * @since 1.14
     */
    open?: boolean;
    /**
     * Suppresses hover opening while true.
     * @since 1.14
     */
    disabled?: boolean;
}

/** `ui.dragItem` props: wraps children as a draggable item for matching `ui.dropZone` targets. */
interface UiDragItemProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /**
     * Optional short display label shown in the drag ghost pill; when omitted, a compact grip indicator is shown instead of raw `data`.
     * @since 1.15
     */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Drag group name matched against `ui.dropZone` targets.
     * @since 1.15
     */
    group: string;
    /**
     * Opaque string payload delivered to `onDragStart`, `onDragOver`, `onDrop`, and `onDragEnd`.
     * @since 1.15
     */
    data: string;
    /**
     * Disables dragging when true.
     * @since 1.15
     */
    disabled?: boolean;
    /**
     * Runs when a drag gesture crosses the drag threshold, with `{ group, data, x, y }`.
     * @since 1.15
     */
    onDragStart?: UiHandler;
    /**
     * Runs when the drag ends or cancels, with `{ group, data, cancelled }`.
     * @since 1.15
     */
    onDragEnd?: UiHandler;
}

/** `ui.dropZone` props: accepts items dragged from matching `ui.dragItem` sources. */
interface UiDropZoneProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Drag group name accepted by this drop zone.
     * @since 1.15
     */
    group: string;
    /**
     * Disables drop targeting when true.
     * @since 1.15
     */
    disabled?: boolean;
    /**
     * Runs as a compatible item drags over this zone, with `{ data, group, placement, x, y }`.
     * @since 1.15
     */
    onDragOver?: UiHandler;
    /**
     * Runs when a compatible item drops onto this zone, with `{ data, group, placement }`.
     * @since 1.15
     */
    onDrop?: UiHandler;
}

/** `ui.splitPane(props, { first, second })` props: two panes separated by a pointer- and keyboard-resizable divider. */
interface UiSplitPaneProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /**
     * Split orientation: `horizontal` (default, left/right) or `vertical` (top/bottom).
     * @since 1.15
     */
    dir?: SplitDirection;
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * First pane size in logical points.
     * @since 1.15
     */
    size?: number;
    /**
     * Minimum first pane size in logical points. Defaults to 80.
     * @since 1.15
     */
    minSize?: number;
    /**
     * Maximum first pane size in logical points.
     * @since 1.15
     */
    maxSize?: number;
    /**
     * Runs as the divider moves or resizes via Shift+Arrow, with `{ size }`.
     * @since 1.15
     */
    onResize?: UiHandler;
}

/** `ui.code` props: inline syntax-highlighted code snippet without requiring a workspace file. */
interface UiCodeProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Source code text to syntax-highlight.
     * @since 1.15
     */
    content: string;
    /**
     * Language name or file extension (for example `rust`, `ts`, `js`, `json`).
     * @since 1.15
     */
    language?: string;
    /**
     * Wraps long lines instead of keeping single-line rows. Defaults to false.
     * @since 1.15
     */
    wrap?: boolean;
    /**
     * Shows a line-number gutter beside each line. Defaults to false.
     * @since 1.15
     */
    lineNumbers?: boolean;
    /**
     * Caps visible viewport height to this many lines (scrolling when content exceeds it).
     * @since 1.15
     */
    maxLines?: number;
}

/** A highlighted source range in `ui.markdown`. */
interface MarkdownHighlight {
    /**
     * 0-based inclusive UTF-8 byte start offset (clamped to character boundaries).
     * @since 1.22
     */
    start: number;
    /**
     * 0-based exclusive UTF-8 byte end offset (clamped to character boundaries).
     * @since 1.22
     */
    end: number;
    /**
     * Highlight style. Defaults to `"match"`.
     * @since 1.22
     */
    kind?: "match" | "current";
}

/** `ui.markdown` props. Native: parsing, shaping, code fences and Mermaid diagrams stay in the host. */
interface UiMarkdownProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The Markdown. */
    source: string;
    /** Body font size in points or preset (`"small"` 12/18, `"normal"` 13/20, `"large"` 14/22). Defaults to 14. */
    size?: number | ControlSize;
    /** Body line height in points. */
    lineHeight?: number;
    /** Words or explicit `{ start, end, kind? }` ranges to highlight. */
    highlights?: (string | MarkdownHighlight)[];
    /** The user can select and copy it. Defaults to true. */
    selectable?: boolean;
    /** The source is still growing: the host keeps the last block open. */
    streaming?: boolean;
    /**
     * Intercepts link clicks with `{ href }` before the host opens the link.
     * @since 1.22
     */
    onLink?: UiHandler;
}

/** `ui.virtualList` props. Native: windowing, the height cache and scroll anchoring stay in the host; The plugin builds only the rows that come into view. */
interface UiVirtualListProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** How many rows. */
    count: number;
    /** A row's height before it is measured. */
    estimatedRowHeight: number;
    /** Change it when rows change. While it stays the same, scrolling builds only rows that enter the view. */
    version: MemoVersion;
    /** Each row's own version, beside `version`: a row is built again when `version` or its own changes, so opening one row rebuilds that row alone. */
    rowVersions?: MemoVersion[];
    /** `false`: the list has no scroll of its own. It sits in a scrolling column (`scrollY: true` on an ancestor), under or among other content, and builds the rows that column shows. Defaults to `true`: the list is its own scroll. */
    scrollY?: boolean;
    /** Builds row `index`, from 0 (0-based). Must be synchronous. */
    renderRow: (index: number) => UiNode;
    /** A stable identity for row `index`, so rows keep their state as the list changes. Defaults to the index. */
    rowKey?: (index: number) => string;
    /** Space between rows. */
    gap?: number;
    /** Runs as the visible rows change, with `event.first` and `event.last`. */
    onVisibleRows?: UiHandler;
    /**
     * Runs when the virtual list scrolls (`event.y`, `event.maxY`, `event.fy`).
     * @since 1.15
     */
    onScroll?: UiHandler;
    /**
     * 0-based row index to scroll into view (matching `renderRow` and `onVisibleRows`). When changed to a valid index in `0..count - 1`, the host scrolls that row into view.
     * @since 1.15
     */
    scrollToIndex?: number;
}

/** `ui.terminalSurface` props. Native: the VT parser, scrollback, glyph grid, IME and PTY stream stay in the host. */
interface UiTerminalSurfaceProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The terminal session, from the `Terminal` service. */
    session?: PtySession;
    /** A font family. Defaults to the user's code font. */
    fontFamily?: string;
    /** Font size in points. */
    fontSize?: number;
    /** Takes keyboard focus. */
    focused?: boolean;
    /** The pane's width in points (`PanelProps.width`): the grid's columns fit it. */
    width?: number;
    /** The pane's height in points: the grid's rows fit it. */
    height?: number;
    /** The narrow window's Terminal view of session `sessionId`: its terminals' tabs over the active one. */
    narrow?: boolean;
    /** The session a `narrow` view shows. */
    sessionId?: string;
}

/** `ui.terminalTabLabel` props. */
interface UiTerminalTabLabelProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The terminal the tab shows. */
    session: PtySession;
    /** Its label. */
    title: string;
    /** The tab is selected. */
    selected?: boolean;
}

/** `ui.browserSurface` props. Native: the browser engine, its compositor, and input forwarding stay in the host. */
interface UiBrowserSurfaceProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Available width of the device preview area. */
    areaWidth?: number;
    /** Available height of the device preview area. */
    areaHeight?: number;
    /** The page, from the `Browser` service. Until the engine runs, the surface shows the engine's state instead: its download, the download's progress, or why it failed. */
    tab: BrowserTab;
    /** Takes keyboard focus. */
    focused?: boolean;
}

/** Device dimensions in CSS pixels and optional display scale. */
interface BrowserViewport {
    /** Width from 1 to 4096. */
    width: number;
    /** Height from 1 to 4096. */
    height: number;
    /** desktop, phone, tablet or windows_tablet. */
    profile: string;
    /** Device preset id. */
    preset?: string;
    /** Display factor, or `null | undefined` to fit the pane. */
    scale?: number;
}

/** `ui.codeView` props. Native: highlighting, the line buffer, the gutter, selection and find stay in the host. */
interface UiCodeViewProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The file, from `Workspace.OpenDocument`. */
    doc: CodeDocument;
    /** Wraps long lines. */
    lineWrap?: boolean;
    /** Shows the gutter. Defaults to true. */
    showLineNumbers?: boolean;
    /** Scrolls to this line, from 1, and highlights it. */
    revealLine?: number;
}

/** `ui.diffView` props. Native: hunk layout, intraline diffing, highlighting and comment anchors stay in the host. */
interface UiDiffViewProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The changes, from `Diff.Open`. */
    diff: DiffDocument;
    /** Split or unified. */
    mode: DiffMode;
    /** Shows unchanged lines in full. */
    expand?: boolean;
    /** Shows only this file's changes, under its header. */
    file?: string;
    /** Scrolls to this line of the new side, from 1, once it shows. */
    revealLine?: number;
    /** Every file as a row that opens to its unified diff, under a header with the totals and Expand all: the narrow Changes view. Its children sit at the header's start. */
    list?: boolean;
}

/** `ui.fileTree` props. Native: tree flattening, file icons and keyboard navigation stay in the host. A secondary click on a row offers the apps that open it. */
interface UiFileTreeProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The tree, from `Workspace.OpenTree`. */
    tree: FileTreeModel;
    /** Shows only these workspace paths and the folders above them, all known at once: a change list rather than the folder's listing. */
    allowed?: string[];
    /** A change letter at the end of these paths' rows: `A`, `D` or `M`. */
    kinds?: Record<string, ChangeKind>;
    /** Lists only the files whose path holds this text, flat, with their counts, instead of the tree. The first is highlighted. */
    filter?: string;
    /** The selected row. */
    selectedPath?: string;
    /** A row to highlight, such as the open file. */
    highlightedPath?: string;
    /** Runs as the user picks a file, with `event.path`. */
    onSelect?: UiHandler;
    /** Runs on a secondary click, with `event.path`, instead of the host's menu. */
    onContextMenu?: UiHandler;
    /** A workspace tree as the narrow Files view: All files and the open files' tabs over the tree, or the open file. */
    narrow?: boolean;
    /** The narrow Files view's width. */
    width?: number;
}

/** `ui.panelSidebar(props, { sidebar, main })` props: a panel's frame with the file sidebar at its start or end, resized by its inner edge (a double click resets it), and the sidebar toggle pinned at the panel's top corner on the sidebar's side. Whether the sidebar shows, its width and the edge it sits on are one preference every panel shares (`Layout.PanelSidebar`); the toggle and Mod+\ flip it, and a right-click on the sidebar or the toggle offers Sidebar position. */
interface UiPanelSidebarProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Prefixes its parts' keys: `<id>-sidebar`, `<id>-sidebar-resize`, `<id>-tree-toggle`. */
    id: string;
    /** Its width until the user drags it. Defaults to 240. */
    width?: number;
    /** The narrowest it gets. Defaults to 200. */
    minWidth?: number;
    /** The widest it gets. Defaults to 480; give 60% of the panel's width when that is less. */
    maxWidth?: number;
    /** Shows the sidebar however the user left it, its toggle disabled (Files' Open file launcher). */
    locked?: boolean;
}

/** The panels' shared file sidebar. */
interface PanelSidebarInfo {
    /** It shows. */
    opened: boolean;
    /** Its width in points. */
    width: number;
    /**
     * The edge of the panel it sits on. With `end`, the toggle is at the panel's top end corner: leave it room at the end of a header or toolbar under it, not at the start.
     * @since 1.9
     */
    side: PanelSidebarSide;
}

/** `ui.openInButton` props: the app's Open in split button. Its mark opens the path in the app the user chose last; its chevron lists the installed apps and Copy path. Nothing where the server's files aren't on this machine. */
interface UiOpenInButtonProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A workspace path, or empty for the workspace folder. */
    path: string;
}

/** `ui.officePages` props. Native: the page column, its scenes, near-viewport loading and the zoom stay in the host. */
interface UiOfficePagesProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A Word document or a deck, from `Office.OpenAsync`. */
    document: OfficeDocument;
    /** The words it shows. */
    labels: OfficePagesLabels;
}

/** `ui.officeSheet` props. Native: frames of the sheet as it scrolls, its headers, the selection and copying stay in the host. */
interface UiOfficeSheetProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** A workbook, from `Office.OpenAsync`; it shows the sheet `Office.SetSheet` chose. */
    document: OfficeDocument;
    /** The words the grid says, in the plugin's language. */
    labels?: OfficeSheetLabels;
}

/** `ui.genUi` props. Native: the outline parser and its animated widgets stay in the host. */
interface UiGenUiProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** The ```` ```ui ```` outline source. */
    source: string;
    /** The source is still growing. */
    streaming?: boolean;
}

/** `ui.progressCircle` props: the app's progress ring. */
interface UiProgressCircleProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** How full, 0 to 100. The arc runs clockwise from twelve o'clock. */
    percentage: number;
    /** Its look. Defaults to `compact`. */
    appearance?: ProgressAppearance;
    /** Width and height in points. Defaults to the appearance's own: 14 or 16. */
    size?: number;
    /** The stroke in the ring's own units. Defaults to 1.5 for `compact`, 3 for `indicator`. */
    strokeWidth?: number;
    /** The track's color. Defaults to `surface-4`. */
    track?: Color;
    /** `indicator` only: a color over the track. Defaults to none. */
    overlay?: Color;
    /** The arc's color. Defaults to `icon-base`. */
    progress?: Color;
}

/** The interface language. */
interface LocaleInfo {
    /** The app's id for it, such as `"de"` or `"zht"`: the name of its catalog file, `locales/<id>.json`. */
    id: string;
    /** Its BCP 47 tag, such as `"de-DE"` or `"zh-Hant"`. */
    tag: string;
    /** Its name in itself, such as `"Deutsch"`. */
    name: string;
    /** Which way it reads. */
    direction: TextDirection;
}

/** How `I18n.Number` writes a number. */
interface NumberFormat {
    /** Defaults to `decimal`. */
    style?: NumberStyle;
    /** Defaults to `standard`. */
    notation?: NumberNotation;
    /** An ISO 4217 code for `currency`. Defaults to `"USD"`. */
    currency?: string;
    /** The most fraction digits. Defaults to 3 for `decimal`, 2 for `currency`, 0 for `percent` and `compact`. */
    maxFraction?: number;
    /**
     * For `currency`, formats with the interface language's localized currency pattern (such as `1.234,50 $` or `1,84 USD`) instead of prefixing the narrow currency symbol. Defaults to false.
     * @since 1.5
     */
    localePattern?: boolean;
}

/** A session's token counts at its last step. */
interface SessionUsage {
    /** Input tokens. */
    input: number;
    /** Output tokens. */
    output: number;
    /** Reasoning tokens. */
    reasoning: number;
    /** Tokens read from the cache. */
    cacheRead: number;
    /** Tokens written to the cache. */
    cacheWrite: number;
}

/** A session as the app holds it. */
interface Session {
    /** The session id. */
    id: string;
    /** The key of the server that owns it: a `ServerInfo.key`, `local` for the app's own server. */
    serverId: string;
    /** Its workspace folder. */
    directory: string;
    /** Its title. */
    title: string;
    /** The parent session of a subagent's session. */
    parentId?: string;
    /** The project it belongs to. `null | undefined` for a folder outside any project. */
    projectId?: string;
    /** The agent it runs with, such as `build`. */
    agent?: string;
    /** The model variant it runs with, such as `high`. `null | undefined` for the model's default. */
    variant?: string;
    /** A turn is running. */
    busy: boolean;
    /** Changes whenever anything here does: put it in a memo's version. */
    version: number;
    /** Changes when its newest messages or its inbox's waiting input do, not as older ones are read or the reader scrolls: the version for a read of its newest messages. */
    messagesVersion: number;
    /** What it cost in USD, its subagents' sessions included. */
    cost: number;
    /** Token counts at the last step with tokens. */
    usage?: SessionUsage;
    /** The provider of the step `usage` came from. */
    usageProviderId?: string;
    /** The model of the step `usage` came from. */
    usageModelId?: string;
    /** The id of the message `usage` came from: the last step with tokens after the last finished compaction and before a staged revert. */
    usageMessageId?: string;
    /** The oldest message Desktop's timeline would hold: its first read on opening the session, a page of 20 per approach of the top since, and every message after. `usage` and the Context tab's counts come from these messages, as Desktop's do. Empty while that is not known yet; `null | undefined` before this window opened the session (every message counts). */
    windowStart?: string;
    /** When the message `usage` came from was created, in milliseconds since the Unix epoch. */
    usageCreated?: number;
    /** The provider of the model the session runs with. */
    providerId?: string;
    /** The model the session runs with. */
    modelId?: string;
    /** When it was created, in milliseconds since the Unix epoch. */
    created?: number;
    /** When it last changed, in milliseconds since the Unix epoch. */
    updated?: number;
    /** How many messages the app holds for it. `null | undefined` before it has read them. */
    messages?: number;
    /**
     * The HTTP status code of the session's last assistant message failure, when it failed with one (such as 402 or 429).
     * @since 1.5
     */
    lastErrorStatus?: number;
    /**
     * Detailed session state distinguishing `waiting-permission`, `waiting-question`, `busy`, `error`, and `idle`.
     * @since 1.15
     */
    status?: SessionStatus;
}

/** A model as the server's catalog names it. */
interface ModelInfo {
    /** The provider's name. `null | undefined` when the catalog does not list the provider. */
    providerName?: string;
    /** The model's name. `null | undefined` when the catalog does not list it. */
    modelName?: string;
    /** Its context window in tokens. */
    contextLimit?: number;
    /** Its output limit in tokens. */
    outputLimit?: number;
    /** Any of its token prices is above zero. */
    paid?: boolean;
}

/** An entry in the host's model catalog (`Models.List`). */
interface ModelEntry {
    /** The provider id. */
    providerId: string;
    /** The model id. */
    modelId: string;
    /** Its display name. */
    name: string;
    /** The provider's display name. */
    providerName?: string;
    /** The provider's integration id, when connected through an integration. */
    integration?: string;
    /** Whether the model is marked free. */
    free: boolean;
    /** Whether any of its token prices is above zero. */
    paid: boolean;
}

/** A short inline annotation a plugin attaches to a model row in the model picker (`Models.SetBadges`). */
interface ModelBadge {
    /** The provider id. */
    providerId: string;
    /** The model id. */
    modelId: string;
    /** Short text shown beside the model name and in its effort flyout. */
    label: string;
    /** Emphasizes the annotation in danger ink (for example, a reached limit or blocked model). */
    critical?: boolean;
    /** Remaining budget in US dollars when the annotation represents a spending cap; used by the composer model trigger when low. */
    left?: number;
}

/** One OpenCode Go allowance window (`rolling`, `weekly`, or `monthly`). */
interface GoUsageWindow {
    /** Percentage of the window used (0..100). */
    percent: number;
    /** Whether requests are currently rate-limited by this window. */
    limited: boolean;
    /** Unix timestamp in milliseconds when the window resets. */
    resetsAt: number;
}

/** OpenCode Go allowance windows published to the model picker header (`Models.SetGoUsage`). */
interface GoUsage {
    /** The 5-hour rolling window. */
    rolling: GoUsageWindow;
    /** The weekly window. */
    weekly: GoUsageWindow;
    /** The monthly window. */
    monthly: GoUsageWindow;
}

/** The model selected in the composer. */
interface ComposerModel {
    /** The provider id. */
    providerId: string;
    /** The model id. */
    modelId: string;
    /** Its display name. */
    name: string;
    /**
     * The selected model variant, such as `high`, or `null | undefined` for the model's default.
     * @since 1.14
     */
    variant?: string;
}

/** A cached server read. */
interface Resource<T = any> {
    /** Its state. */
    status: ResourceStatus;
    /** The answer as JSON, when it is JSON and the read didn't ask for `items`. */
    json?: T;
    /** For a read that asked for them, the items its answer lists (`{ "data": [...] }` or `[...]`), split off the UI thread; `json` is the rest of the answer then. */
    items?: ResourceItem[];
    /** The answer as text. */
    text?: string;
    /** Why it failed. */
    error?: string;
    /** Changes with every new answer: put it in a memo's version. */
    generation: number;
}

/** One item a read's answer lists. */
interface ResourceItem {
    /** Its `id`. */
    id: string;
    /** Its `type`. */
    kind: string;
    /** Its `time.created`. */
    created?: number;
    /** Its JSON. */
    text: string;
}

/** A server's answer. */
interface ServerResponse<T = any> {
    /** A 2xx status. */
    ok: boolean;
    /** The HTTP status. 0 when nothing answered. */
    status: number;
    /** The body as JSON, when it is JSON. */
    json?: T;
    /** The body as text. */
    text: string;
    /** Why it failed. */
    error?: string;
}

/** One event from the server's event stream. */
interface ServerEvent<T = any> {
    /** The event type, such as `"session.updated"`. */
    type: string;
    /** The event's payload. */
    data: T;
    /** The key of the server that sent it: a `ServerInfo.key`, `local` for the app's own server. */
    serverId: string;
    /**
     * Alias for `serverId`, populated on multi-server `Server.OnEvent` subscriptions.
     * @since 1.22
     */
    server?: string;
    /** The workspace folder it concerns. */
    directory?: string;
}

/** Opaque, revocable per-consumer handle (`btab_<uuid>`) returned by `BrowserContract.experimental.open`. */
type ExperimentalBrowserTab = string;

/** Session reference accepted by `BrowserContract` methods (in addition to a bare session id or `<server>\n<id>` key string). */
interface BrowserSessionRef {
    /**
     * Session id.
     * @since 1.22
     */
    id?: string;
    /**
     * Alternate session id field.
     * @since 1.22
     */
    sessionID?: string;
    /**
     * Composite `<server>\n<id>` session key.
     * @since 1.22
     */
    key?: string;
    /**
     * Optional server key.
     * @since 1.22
     */
    server?: string;
}

/** Per-consumer experimental browser tab lifecycle on `BrowserContract`. */
interface BrowserContractExperimental {
    /**
     * Synchronously allocates a revocable consumer-owned handle and schedules opening `url` in the session's browser pane.
     * @capability embeds
     * @platform desktop
     * @since 1.22
     */
    open(session: string | BrowserSessionRef, url: string): ExperimentalBrowserTab;
    /**
     * Synchronously checks ownership and schedules closing a previously opened consumer-owned browser tab; returns `false` if released or taken over.
     * @capability embeds
     * @platform desktop
     * @since 1.22
     */
    close(tab: ExperimentalBrowserTab): boolean;
}

/** Host-provided narrow contract returned by `Contracts.Use("browser")`. Requires capability `"embeds"` on desktop. */
interface BrowserContract {
    /**
     * Whether `session` is currently the window's routed, browser-eligible session (does not guarantee an open tab exists).
     * @platform desktop
     * @since 1.22
     */
    attached(session: string | BrowserSessionRef): boolean;
    /**
     * Whether the caller may open a browser tab or preview for `session` (false when remote preview is disallowed or `embeds` is missing).
     * @platform desktop
     * @since 1.22
     */
    canOpen(session: string | BrowserSessionRef, path?: string): boolean;
    /**
     * Opens `url` in the session's browser pane.
     * @capability embeds
     * @platform desktop
     * @since 1.22
     */
    open(session: string | BrowserSessionRef, url: string): void;
    /**
     * Opens a workspace file in the session's browser pane.
     * @capability embeds
     * @platform desktop
     * @since 1.22
     */
    openFile(session: string | BrowserSessionRef, path: string): void;
    /**
     * Experimental consumer-owned browser tab controls.
     * @since 1.22
     */
    readonly experimental: BrowserContractExperimental;
}

/** Options for `App.*Data*Async` confined plugin storage calls. */
interface DataFileOptions {
    /**
     * When true, scope to `App.TempDir()` instead of `App.PluginDataDir()`.
     * @since 1.22
     */
    temp?: boolean;
    /**
     * When true (default for writes), create missing parent folders inside the plugin's directory.
     * @since 1.22
     */
    createDirs?: boolean;
}

/** Geometry and scale of one connected OS display. */
interface DisplayInfo {
    /**
     * Human-readable monitor name, when reported by the OS.
     * @since 1.22
     */
    name?: string;
    /**
     * Display origin X coordinate.
     * @since 1.22
     */
    x: number;
    /**
     * Display origin Y coordinate.
     * @since 1.22
     */
    y: number;
    /**
     * Display width.
     * @since 1.22
     */
    width: number;
    /**
     * Display height.
     * @since 1.22
     */
    height: number;
    /**
     * Usable work-area origin X (excluding taskbar/dock/menu bar).
     * @since 1.22
     */
    workX: number;
    /**
     * Usable work-area origin Y.
     * @since 1.22
     */
    workY: number;
    /**
     * Usable work-area width.
     * @since 1.22
     */
    workWidth: number;
    /**
     * Usable work-area height.
     * @since 1.22
     */
    workHeight: number;
    /**
     * DPI scale factor (physical pixels per logical point).
     * @since 1.22
     */
    scale: number;
    /**
     * True for the primary OS display.
     * @since 1.22
     */
    primary: boolean;
}

/** Position and content size of the owning parent window. */
interface WindowBounds {
    /**
     * Outer frame X coordinate.
     * @since 1.22
     */
    x: number;
    /**
     * Outer frame Y coordinate.
     * @since 1.22
     */
    y: number;
    /**
     * Content width.
     * @since 1.22
     */
    width: number;
    /**
     * Content height.
     * @since 1.22
     */
    height: number;
    /**
     * DPI scale factor.
     * @since 1.22
     */
    scale: number;
}

/** A server the app lists. */
interface ServerInfo {
    /** Its key: `local` for the app's own server, `<plugin>:<id>` for a contributed server, or the address of a server added by address. */
    key: string;
    /** Its display name. */
    name: string;
    /** Its badge, such as `"SSH"`. */
    label?: string;
    /** Where it stands. */
    state: ServerState;
    /** It runs on this machine. */
    isLocal: boolean;
    /** This window works with it now: the server of the session or draft it shows, or of its Home. */
    current: boolean;
    /** The version it reported. */
    version?: string;
}

/** A server's latest health check. */
interface ServerHealth {
    /** It answered. */
    healthy: boolean;
    /** The version it reported. */
    version?: string;
    /** This app does not support that version. */
    incompatible?: boolean;
    /** A check is in flight. */
    checking?: boolean;
}

/** How to reach a ready server. */
interface ServerEndpoint {
    /** The base URL. */
    url: string;
    /** The HTTP basic password. The user name is always `opencode`. */
    password?: string;
}

/** One server a server source lists. Its key is `<plugin>:<id>`. */
interface ServerEntry {
    /** The entry's id within the source. */
    id: string;
    /** The display name. */
    name: string;
    /** A short badge after the name, such as `"WSL"`. */
    label?: string;
    /** Where it stands. */
    state: ServerState;
    /** False keeps it out of the app's server list. Settings still shows it. Defaults to true. */
    listed?: boolean;
    /** The plugin keeps it reachable, as an SSH tunnel does: while the app checks a new endpoint, it shows a connecting spinner, not an unknown dot. Defaults to false. */
    managed?: boolean;
    /** Its endpoint, once `ready`. */
    http?: ServerEndpoint;
}

/** HTTP basic credentials. */
interface BasicAuth {
    /** The user name. */
    user: string;
    /** The password. */
    password: string;
}

/** An HTTP request. */
interface HttpRequest {
    /** The URL. */
    url: string;
    /** Defaults to GET. */
    method?: HttpMethod;
    /** Request headers. */
    headers?: Record<string, string>;
    /** A text body. */
    body?: string;
    /** A JSON body, instead of `body`. Sets the content type. */
    json?: any;
    /** Sends `Authorization: Basic`. */
    basicAuth?: BasicAuth;
    /** Seconds before it gives up. Defaults to 30. */
    timeout?: number;
    /**
     * A binary request body, instead of `body` or `json`.
     * @since 1.15
     */
    bytes?: Uint8Array;
    /**
     * How to decode the response body: `"text"` (default) or `"bytes"` (returns `bytes` `Uint8Array`, up to 64 MiB).
     * @since 1.15
     */
    responseType?: HttpResponseType;
}

/** An HTTP answer. */
interface HttpResponse<T = any> {
    /** A 2xx status. */
    ok: boolean;
    /** The HTTP status. 0 when nothing answered. */
    status: number;
    /** Response headers, with lowercase names. */
    headers: Record<string, string>;
    /** The body as text. */
    text: string;
    /** The body as JSON, when it is JSON. */
    json?: T;
    /** Why it failed. */
    error?: string;
    /**
     * The raw response body as a `Uint8Array` when `responseType` is `"bytes"`.
     * @since 1.15
     */
    bytes?: Uint8Array;
}

/** A process to start. */
interface ProcessSpec {
    /** The program, as a path or a name on PATH. */
    program: string;
    /** Its arguments, passed as they are, without a shell. */
    args?: string[];
    /** Variables to add to the app's environment. */
    env?: Record<string, string>;
    /** Its working folder. */
    cwd?: string;
    /** Written to its stdin first. Stdin then closes unless `keepStdin` is set. */
    stdin?: string;
    /** Keeps stdin open for `Write`. */
    keepStdin?: boolean;
    /** Seconds before the host kills it. */
    timeout?: number;
    /** How it encodes its output. Defaults to UTF-8, or UTF-16LE when its first output reads as that. */
    encoding?: TextEncoding;
    /** Sends stderr to a file rather than a pipe, read back as one `stderr` chunk as it exits: for programs that never exit after writing to a stderr pipe, as Windows' OpenSSH does after a failure. */
    stderrFile?: boolean;
    /**
     * When true, the child process is detached and is not killed when the plugin disposes or the app quits.
     * @since 1.15
     */
    detached?: boolean;
}

/** How a process ended. */
interface ProcessExit {
    /** Its exit code, when it has one. */
    code?: number;
    /** Why it could not start. */
    error?: string;
    /** Its timeout killed it. */
    timedOut: boolean;
    /** `Kill`, or the plugin going away, ended it. */
    killed: boolean;
}

/** A finished process and all its output. */
interface ProcessOutput {
    /** It ran and exited with 0. */
    ok: boolean;
    /** Its exit code. */
    code?: number;
    /** Everything it wrote to stdout. */
    stdout: string;
    /** Everything it wrote to stderr. */
    stderr: string;
    /** Why it could not start. */
    error?: string;
    /** Its timeout killed it. */
    timedOut: boolean;
    /**
     * Raw stdout bytes when `encoding` is `"bytes"`.
     * @since 1.22
     */
    stdoutBytes?: Uint8Array;
    /**
     * Raw stderr bytes when `encoding` is `"bytes"`.
     * @since 1.22
     */
    stderrBytes?: Uint8Array;
}

/** A process the host supervises. The host kills it when the plugin half that started it goes away. */
interface ProcessHandle {
    /** The host's id for it. */
    readonly Id: number;
    /** It has not exited. */
    Running(): boolean;
    /** Writes to its stdin, then closes stdin when `close` is true. False when stdin is closed. */
    Write(text: string, close?: boolean): boolean;
    /**
     * Writes raw bytes to its stdin, then closes stdin when `close` is true. False when stdin is closed.
     * @since 1.22
     */
    WriteBytes(bytes: Uint8Array, close?: boolean): boolean;
    /** Kills it. `Exited` follows. */
    Kill(): void;
    /** Resolves when the process exits. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    WaitAsync(): Promise<ProcessExit>;
    /** Fires with each chunk of output, line-buffered. */
    readonly Output: Signal<[ProcessStream, string]>;
    /**
     * Fires with each raw output chunk when `encoding` is `"bytes"`.
     * @since 1.22
     */
    readonly OutputBytes: Signal<[ProcessStream, Uint8Array]>;
    /** Fires once as it exits. */
    readonly Exited: Signal<[ProcessExit]>;
}

/** A value the host saves for this plugin with the app's state. */
interface StoreValue<T> {
    /** The value, or the default. */
    Get(): T;
    /** Saves a new value. It must be plain data: `null | undefined`, booleans, numbers, strings, arrays and plain objects of them. Setting the value it already holds writes nothing. */
    Set(value: T): void;
    /** Changes with every `Set`: put it in a memo's version. */
    Version(): number;
    /** Fires with the new value, also when another window sets it. */
    readonly Changed: Signal<[T]>;
}

/** A value the host saves for this plugin per session. Each keeps the 50 sessions used last (read or set): a 51st session's value replaces the one used longest ago. */
interface SessionStoreValue<T> {
    /** The session's value, or the default. */
    Get(sessionId: string): T;
    /** Saves a new value for the session. It must be plain data. Setting the value it already holds writes nothing. */
    Set(sessionId: string, value: T): void;
    /** Changes with every `Set` for any session: put it in a memo's version. */
    Version(): number;
    /** Fires with the session id and its new value. */
    readonly Changed: Signal<[string, T]>;
}

/** A button on a toast. */
interface ToastAction {
    /** The button's label. */
    label: string;
    /** Shows this path in the system's file manager. */
    revealPath?: string;
    /** Opens this URL in the system's browser. */
    openUrl?: string;
    /** Runs when the user clicks it. The toast then closes. */
    run?: () => void;
    /** Its look: `primary` (the default) or `secondary`. */
    variant?: ToastActionVariant;
}

/** What a toast shows. */
interface ToastSpec {
    /** The headline. */
    title: string;
    /** More detail under the title. */
    description?: string;
    /** The tone. Defaults to `default`. */
    variant?: ToastVariant;
    /** An icon before the title. */
    icon?: IconName;
    /** Seconds before it closes. Ignored when `persistent`. Defaults to 5. */
    duration?: number;
    /** Stays until the user or `Dismiss` closes it. */
    persistent?: boolean;
    /** Buttons, in order. */
    actions?: ToastAction[];
}

/** One toast the plugin showed. It closes when the plugin goes away. */
interface ToastHandle {
    /** Closes it. Does nothing once it closed. */
    Dismiss(): void;
    /** Replaces what it shows, in place. */
    Update(spec: ToastSpec): void;
}

/** Where to open one of this plugin's popovers. */
interface PopoverOpenSpec<TData = Record<string, any>> {
    /** The popover's id, from `ctx.AddPopover`. */
    id: string;
    /** The `key` of the element it opens beside (optional when `x` and `y` are given). */
    anchorKey?: string;
    /**
     * Viewport X coordinate in points when anchoring without `anchorKey`.
     * @since 1.22
     */
    x?: number;
    /**
     * Viewport Y coordinate in points when anchoring without `anchorKey`.
     * @since 1.22
     */
    y?: number;
    /**
     * Cross-axis shift in points along the anchor edge.
     * @since 1.22
     */
    offset?: number;
    /** The `key` of the button that opens it, which takes focus back when it closes (Kobalte's `onCloseAutoFocus`), however it was opened. Defaults to what had focus when it opened. */
    triggerKey?: string;
    /** The anchor's side. Defaults to below. */
    side?: Side;
    /** Alignment along that side. Defaults to start. */
    align?: Align;
    /** Points between the anchor and the popover. */
    gap?: number;
    /** Passed to the popover's render as `props.data`. */
    data?: TData;
    /** How it appears. */
    transition?: Transition;
}

/** One entry of a menu. */
interface MenuEntry {
    /** Defaults to `item`. */
    kind?: MenuEntryKind;
    /** An item's id, returned when the user picks it. */
    id?: string;
    /** An item's label, or a group's title. */
    title?: string;
    /** An item's icon. */
    icon?: IconName;
    /** Muted text at an item's end. */
    detail?: string;
    /** A published command id whose shortcut the item shows. */
    keybind?: string;
    /** A literal shortcut the item shows, such as `"mod+plus"`, when no command has it. */
    keys?: string;
    /**
     * Shortcut label or chord displayed as keycap chips (takes precedence over `keys`).
     * @since 1.22
     */
    shortcut?: string;
    /** False shows the item disabled. Defaults to true. */
    enabled?: boolean;
    /** A destructive item. */
    danger?: boolean;
    /** Shows a check mark. */
    checked?: boolean;
    /**
     * Nested submenu entries opened beside this row.
     * @since 1.15
     */
    children?: MenuEntry[];
}

/** A menu to open beside an element or at window coordinates. */
interface MenuOpenSpec {
    /** The `key` of the element it opens beside (optional when `x` and `y` are provided). */
    anchorKey?: string;
    /**
     * Window X coordinate in logical points when opening at a point.
     * @since 1.15
     */
    x?: number;
    /**
     * Window Y coordinate in logical points when opening at a point.
     * @since 1.15
     */
    y?: number;
    /** Its entries. */
    items: MenuEntry[];
    /** Its accessible name. */
    label?: string;
    /** The anchor's side. Defaults to below. */
    side?: Side;
    /** Alignment along that side. Defaults to start. */
    align?: Align;
    /** Its minimum width in points. */
    minWidth?: number;
    /** Its width in points. */
    width?: number;
}

/** A new session's draft, opened with `Layout.OpenDraft`. */
interface DraftSpec {
    /** The server it runs on: a `ServerInfo.key`. Defaults to the server this window works with. */
    serverKey?: string;
    /** Its workspace folder on that server. */
    directory: string;
    /** Text typed into its composer. */
    prompt?: string;
}

/** How to open a panel tab. */
interface OpenPanelOptions {
    /** The session. Defaults to the routed session. */
    sessionId?: string;
    /** The tab of an instance panel. */
    instance?: string;
    /** Opens the tab without selecting it or switching the narrow-screen view. */
    background?: boolean;
    /** How the side region opens. */
    transition?: Transition;
    /**
     * How to place or activate the panel tab (`open`, `preview`, `append`, or `select`).
     * @since 1.15
     */
    mode?: OpenPanelMode;
    /**
     * Optional physical pane preference when opening a closed panel tab (`side`, `split`, or `bottom`).
     * @since 1.16
     */
    pane?: ResolvedPanelPane;
}

/** A local link the app routes to a link handler. */
interface Link {
    /** The target: a path, a URL or a `file://` link. */
    href: string;
    /** The plugin that produced the linked item. */
    origin?: string;
    /** The path is a known workspace file, not a guess from text. */
    exact?: boolean;
    /** Must not switch the narrow-screen view. */
    background?: boolean;
    /** The workspace-relative folder the link was written in. */
    base?: string;
    /** The session the link belongs to. */
    sessionId?: string;
}

/** A system notification. It follows the user's notification settings. */
interface NotificationSpec {
    /**
     * Optional deduplication key. Reusing an id deduplicates repeats and cross-window alerts.
     * @since 1.15
     */
    id?: string;
    /** The title. */
    title: string;
    /** The text under it. */
    body?: string;
    /** Clicking it opens this session. */
    sessionId?: string;
    /**
     * Optional server key paired with `sessionId` when clicking the notification.
     * @since 1.15
     */
    server?: string;
    /**
     * Follows the user's Agent (`default`) or Errors (`error`) notification preference.
     * @since 1.15
     */
    variant?: NotificationVariant;
    /** Plays the user's notification sound. */
    sound?: boolean;
    /**
     * Called when the user clicks the OS notification. Cleared automatically on plugin reload or stop.
     * @since 1.15
     */
    onClick?: () => void;
}

/** The window's theme. */
interface ThemeInfo {
    /** The theme's key. */
    id: string;
    /** Its display name. */
    name: string;
    /** The color scheme in use. */
    scheme: ColorScheme;
}

/** Where a file was saved. */
interface SaveResult {
    /** Its path. */
    path?: string;
    /** Why it could not be saved. */
    error?: string;
}

/** A file's text. */
interface ReadResult {
    /** Its text, as UTF-8. */
    text?: string;
    /** Why it could not be read. */
    error?: string;
}

/** An app that can open a path, such as an editor or a file manager. */
interface OpenInApp {
    /** Its id, for `Workspace.OpenIn`. */
    id: string;
    /** Its display name. */
    name: string;
    /** Its icon. */
    icon?: ImageId;
}

/** A file open for `ui.codeView`. The host closes it when the plugin half goes away. */
interface CodeDocument {
    /** Its path. */
    readonly Path: string;
    /** Changes when its content does: put it in a memo's version. */
    Version(): number;
    /** The file no longer exists. */
    Missing(): boolean;
    /** The file is not text. */
    Binary(): boolean;
    /** Reads it again. */
    Reload(): void;
    /** Releases it. */
    Close(): void;
    /** Fires when its content changes on disk. */
    readonly Changed: Signal<[]>;
}

/** A folder's tree for `ui.fileTree`. */
interface FileTreeModel {
    /** The root folder. */
    readonly Root: string;
    /** Expands a folder. */
    Expand(path: string): void;
    /** Collapses a folder. */
    Collapse(path: string): void;
    /** Shows only paths that match a fuzzy query. An empty query shows all. */
    SetFilter(query: string): void;
    /** The files whose path holds `query`, best first: what `ui.fileTree`'s `filter` lists for it. */
    Find(query: string): string[];
    /** Expands the folders above a path and scrolls its row into view. */
    Reveal(path: string): void;
    /** Reads the folder again. */
    Refresh(): void;
    /** Changes when the tree does. */
    Version(): number;
    /** Releases it. */
    Close(): void;
    /** Fires when the tree changes. */
    readonly Changed: Signal<[]>;
}

/** A diff's size. */
interface DiffTotals {
    /** Changed files. */
    files: number;
    /** Added lines. */
    added: number;
    /** Removed lines. */
    removed: number;
}

/** One changed file. */
interface DiffFile {
    /** Its path. */
    path: string;
    /** `added`, `modified`, `deleted` or `renamed`. */
    status: string;
    /** Added lines. */
    added: number;
    /** Removed lines. */
    removed: number;
}

/** Which changes to open. */
interface DiffOpenSpec {
    /** The session. */
    sessionId: string;
    /** What to compare. */
    source: DiffSource;
    /** A `turn` source's user message. */
    messageId?: string;
}

/** A set of changes for `ui.diffView`. */
interface DiffDocument {
    /** Its size. */
    Totals(): DiffTotals;
    /** Its files. */
    Files(): DiffFile[];
    /** Compares something else. */
    SetSource(source: DiffSource, messageId?: string): void;
    /** What it compares. */
    Source(): DiffSource;
    /** What it can compare in this folder: `branch` only on a branch other than the default one. */
    Sources(): DiffSource[];
    /** How the read went. */
    Status(): DiffStatus;
    /** Reads again after a failure. */
    Retry(): void;
    /** Why the read failed, in the app's words, while `Status` is `error` or `offline`. */
    Error(): string | null;
    /** The file the preview shows: the one focused last while it still changed, else the first the server lists. */
    Active(): string | null;
    /** Shows a changed file in the preview, and selects it in the tree. */
    Focus(path: string): void;
    /** Its changed files as a tree for `ui.fileTree`, every folder open until the user shuts it. */
    Tree(): FileTreeModel;
    /** A read is in flight. */
    Loading(): boolean;
    /** Changes when the changes do. */
    Version(): number;
    /** Releases it. */
    Close(): void;
    /** Fires when the changes change. */
    readonly Changed: Signal<[]>;
}

/** A terminal session to start on the server. */
interface TerminalSpec {
    /** The workspace folder. */
    directory: string;
    /** The shell's working folder. Defaults to `directory`. */
    cwd?: string;
    /** Its initial title. */
    title?: string;
    /** A program to run instead of the user's shell. */
    command?: string;
    /** Its arguments. */
    args?: string[];
}

/** A terminal session for `ui.terminalSurface`. */
interface PtySession {
    /** The server's id for it. */
    readonly Id: string;
    /** Its title, as the shell sets it. */
    Title(): string;
    /** Its process has not exited. */
    Running(): boolean;
    /** Types text into it. */
    Write(text: string): void;
    /** Ends it. */
    Close(): void;
    /** Fires with the exit code as its process exits. */
    readonly Exited: Signal<[number | undefined]>;
    /** Fires with the new title. */
    readonly TitleChanged: Signal<[string]>;
}

/** One terminal of a session, as its tab lists it. */
interface TerminalInfo {
    /** The server's id for it. */
    id: string;
    /** Its title, as the shell or a rename set it. Empty before the server names it. */
    title: string;
    /** Its place among the session's terminals, from 1: what a default title says. */
    number: number;
    /** Listed only to hold a restored tab until the server lists the session's terminals. */
    hidden: boolean;
}

/** How `Workspace.OpenFile` opens a file. */
interface OpenFileOptions {
    /** Opens it in the preview tab, which the next preview replaces, instead of a kept one. */
    preview?: boolean;
    /** The first line to select and scroll into view, from 1. */
    startLine?: number;
    /** The last line to select. Defaults to `startLine`. */
    endLine?: number;
}

/** The terminal tab `Terminal.OpenAsync` showed. */
interface TerminalOpened {
    /** The terminal's id; `null | undefined` when the session has none and can't start one. */
    id?: string;
    /** Where a session's first terminal opens (Settings > Terminal): `side` or `bottom`. */
    placement: string;
}

/** A page to open. */
interface BrowserOpenSpec {
    /** The URL, or a local `:port`. Defaults to `about:blank`. */
    url: string;
    /** The session whose side region gets the page's tab. Defaults to the routed session. */
    sessionId?: string;
    /** Opens the tab without moving the keyboard: focus stays where it is. */
    background?: boolean;
    /** The side-region pane (`side`, `split`, or `bottom`) to open the page's tab in. */
    pane?: string;
}

/** Where to show a page's tab. */
interface BrowserShowOptions {
    /** The session whose side region shows it. Defaults to the routed session. */
    sessionId?: string;
    /** Selects the tab without moving the keyboard. */
    background?: boolean;
}

/** One page of a session, as its tab lists it. */
interface BrowserTabInfo {
    /** The host's id for it. */
    id: string;
    /** Its address; empty for a blank page. */
    url: string;
    /** Its title; empty before the page names itself. */
    title: string;
    /** The page exists. A stored tab the engine never opened in this run is listed, not open. */
    open: boolean;
}

/** Where the browser engine stands. */
interface BrowserEngine {
    /** Its state. */
    state: BrowserEngineState;
    /** Why it failed, for `failed`. */
    message?: string;
    /** The engine that runs (or last ran) keeps a page's downloads for `BrowserTab.Files`; false before one has run, and for an engine from before downloads. */
    downloads: boolean;
    /** The engine that runs (or last ran) confines frame and sub-resource requests to the page's URL policy; false before one has run, and for an engine from before URL policy. */
    policy: boolean;
}

/** An element the user picked in a page with the element picker. */
interface BrowserPick {
    /** The page. */
    tabId: string;
    /** The element's `@eN` reference. */
    ref: string;
    /** A CSS selector for it. */
    selector: string;
}

/** A page in the app's browser, for `ui.browserSurface`. */
interface BrowserTab {
    /** The host's id for it. */
    readonly Id: string;
    /** The page exists: it hasn't closed. */
    IsOpen(): boolean;
    /** The current URL. */
    Url(): string;
    /** The page title. */
    Title(): string;
    /** A load is in flight. */
    Loading(): boolean;
    /** History has an earlier page. */
    CanGoBack(): boolean;
    /** History has a later page. */
    CanGoForward(): boolean;
    /** The page's zoom: 1 at 100%. */
    Zoom(): number;
    /** The element picker waits for a click in the page. */
    Inspecting(): boolean;
    /** What the page downloaded, oldest first: each file in the engine's private downloads folder, with no dialog, until its tab closes or the engine ends; one over 5 MiB is cancelled, and a tab keeps at most 64. Empty with an engine that doesn't keep downloads (`Browser.Engine().downloads`). */
    Files(): BrowserFile[];
    /** Why the page shows no document: the engine's error for a load that failed (`net::ERR_CONNECTION_REFUSED`), or `page_crashed` when its renderer went away; `null | undefined` while it shows one. A reload or another address loads it again. */
    LoadError(): string | null;
    /** Why the last navigation was refused while keeping the page (`browser.address.credentials`, `browser.address.workspace`, `browser.address.web`, or `ERR_BLOCKED_BY_CLIENT`); `null | undefined` once an allowed navigation starts. */
    Refusal(): string | null;
    /** Count of refused navigations on this page, so a repeated refusal still ends the address field's hold. */
    Rejected(): number;
    /** Loads a URL, or a local `:port`. */
    Navigate(url: string): void;
    /** Goes back. */
    Back(): void;
    /** Goes forward. */
    Forward(): void;
    /** Reloads. */
    Reload(): void;
    /** Stops loading. */
    Stop(): void;
    /** Zooms the page in or out a step, or back to 100%. The site keeps its zoom. */
    SetZoom(direction: BrowserZoom): void;
    /** Starts or stops the element picker; without an argument, toggles it. A pick fires `Browser.Picked`. */
    Inspect(enabled?: boolean): void;
    /** The fixed CSS viewport, or `null | undefined` when the page follows the pane. */
    Viewport(): BrowserViewport | null;
    /**
     * Apply a device viewport in a local or dev build, or `null | undefined` to restore the page.
     * @channel local, dev
     */
    SetViewport(viewport?: BrowserViewport): void;
    /** Outlines the DevTools backend node `nodeId` in the page, or clears the outline. */
    Highlight(nodeId?: number): void;
    /** Selects its tab in a session's side region, opening the region and adding the tab when it isn't there. */
    Show(options?: BrowserShowOptions): void;
    /** Closes the page and its tab. */
    Close(): void;
    /** Sends one allow-listed DevTools protocol command and returns its result. Raises when the method or parameters are not permitted, when the engine fails, or after 10 seconds. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    DevtoolsAsync(method: string, params?: Record<string, any>, targetSessionId?: string): Promise<any>;
    /** Counts the cookies in use for the page's HTTP(S) address; 0 for blank or workspace file pages. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    SiteCookiesAsync(): Promise<number>;
    /** Deletes cookies and origin storage for the page's HTTP(S) address and reloads the page. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    ClearSiteAsync(): Promise<void>;
    /** Reads a completed download of the page: its text when it is UTF-8, else its bytes in base64. Raises when the file is unknown, still downloading, failed, or over 5 MiB. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    ReadFileAsync(fileId: string): Promise<BrowserFileContents>;
}

/** A file a page downloaded (`BrowserTab.Files`). */
interface BrowserFile {
    /** `file_<n>`, for `BrowserTab.ReadFileAsync`. */
    id: string;
    /** The name the page gave it. */
    name: string;
    /** Its MIME type. */
    mime: string;
    /** Bytes received so far. */
    bytes: number;
    /** `pending`, `completed` or `failed`. */
    state: string;
    /** Why it failed: `too_large`, `canceled`, or Chromium's interrupt reason (`network_failed`, `file_no_space`, ...). */
    error?: string;
}

/** A downloaded file's contents (`BrowserTab.ReadFileAsync`). */
interface BrowserFileContents {
    /** The name the page gave it. */
    name: string;
    /** Its MIME type. */
    mime: string;
    /** Its size. */
    bytes: number;
    /** Its text, when it is UTF-8. */
    text?: string;
    /** Its bytes in base64, when it isn't. */
    base64?: string;
}

/** An Office file the host opened, laid out on a thread of its own. `ui.officePages` and `ui.officeSheet` draw it; `Office.Close` releases it. */
interface OfficeDocument {
    /** The host's id for it. */
    id: number;
    /** Its format. */
    kind: OfficeKind;
    /** Pages or slides; 0 for a workbook. */
    pages: number;
    /** A workbook's sheet names, in order. */
    sheets: string[];
}

/** What `Office.OpenAsync` found: the file's size and first bytes, and the document when they are an Office Open XML package that opened. */
interface OfficeFile {
    /** The file's size in bytes. */
    size: number;
    /** What its first bytes are. */
    signature: OfficeSignature;
    /** The opened document; `null | undefined` when the bytes are no package or the engine failed. */
    document?: OfficeDocument;
    /** Why it did not open. */
    error?: string;
}

/** The words `ui.officePages` shows, in the plugin's language. */
interface OfficePagesLabels {
    /** A page's label, `{{number}}` its number from 1: "Page {{number}}" or "Slide {{number}}". */
    page: string;
    /** The badge under a hidden slide. */
    hiddenSlide?: string;
    /** Over a page that could not be drawn. */
    failed: string;
    /** The label of a slide's notes. */
    speakerNotes?: string;
    /** Under the last page when the rest could not be laid out. */
    layoutFailed?: string;
}

/** The words `ui.officeSheet` says: the grid's name for screen readers, and the notices a copy shows. */
interface OfficeSheetLabels {
    /** The grid's accessible name: the sheet's name. */
    name?: string;
    /** The toast when a copy holds more than 200,000 cells. */
    copyTooLarge?: string;
    /** The toast when the cells could not be read. */
    copyFailed?: string;
}

/** Where the app updater stands. */
interface UpdaterState {
    /** The phase. */
    phase: UpdaterPhase;
    /** The available version. */
    version?: string;
    /** How far the staging step (`stage`) is, 0 to 1. Missing while it can't say. */
    progress?: number;
    /** The release notes, as Markdown. */
    notes?: string;
    /** Why it failed. */
    error?: string;
    /**
     * The step a release staging now is at: while `downloading`, or behind a `ready` update a newer one replaces.
     * @since 1.19
     */
    stage?: UpdaterStage;
    /**
     * While `stage` is `downloading`: the bytes so far.
     * @since 1.19
     */
    bytesDownloaded?: number;
    /**
     * While `stage` is `downloading`: the download's size in bytes.
     * @since 1.19
     */
    totalBytes?: number;
    /**
     * The release staging now: `version` while downloading, or a newer one behind a `ready` update.
     * @since 1.19
     */
    stagingVersion?: string;
    /**
     * Whether this install supports staging and installing updates automatically on quit (macOS, Windows, and self-updatable Linux installs such as writable AppImages).
     * @since 1.19
     */
    supportsInstallOnQuit: boolean;
}

/** Keeps the display awake while held. */
interface PowerLock {
    /** Lets the display sleep again. */
    Release(): void;
}

/** A QR code's module matrix. */
interface QrCode {
    /** Modules per side. */
    size: number;
    /** `size * size` modules, row by row: true is dark. */
    modules: boolean[];
    /** Its dark modules inside a 4-module quiet zone, as an icon `ui.icon` draws crisp at any size in its color. */
    icon: IconName;
}

/** Where an image stands, from `Images.State`. */
interface ImageState {
    /** Loading, loaded or failed. */
    status: ImageStatus;
    /** Its width in pixels, once loaded. */
    width?: number;
    /** Its height in pixels, once loaded. */
    height?: number;
    /** Why it failed. */
    error?: string;
}

/** Initial playback options for `Video.Open`. */
interface VideoOpenOptions {
    /**
     * Start playing immediately. Defaults to false.
     * @since 1.14
     */
    playing?: boolean;
    /**
     * Start muted. Defaults to false.
     * @since 1.14
     */
    muted?: boolean;
    /**
     * Loop playback at end-of-stream. Defaults to false.
     * @since 1.14
     */
    loop?: boolean;
    /**
     * Initial audio gain in `[0, 1]`. Defaults to 1.
     * @since 1.14
     */
    volume?: number;
}

/** Playback state and metadata of a video handle, from `Video.State`. */
interface VideoState {
    /** Explicit playback lifecycle state. */
    status: VideoStatus;
    /** Whether the player is currently playing. */
    playing: boolean;
    /** Whether audio is muted. */
    muted: boolean;
    /** Whether playback loops. */
    loop: boolean;
    /** Current audio gain in `[0, 1]`. */
    volume: number;
    /**
     * Playback speed multiplier, including while paused.
     * @since 1.23
     */
    rate: number;
    /** Current playback position in seconds. */
    time: number;
    /** Total duration in seconds, or 0 until known. */
    duration: number;
    /** Natural video width in pixels, or 0 until known. */
    width: number;
    /** Natural video height in pixels, or 0 until known. */
    height: number;
    /** Failure message when `status` is `failed`. */
    error?: string;
}

/** A snapshot of the current clip from `Audio.Position`. */
interface AudioPosition {
    /** Playback position in seconds. */
    time: number;
    /** Clip length in seconds, or 0 until known. */
    duration: number;
    /** Playback speed multiplier, including while paused. */
    rate: number;
}

/** Options for `Audio.SpeakAsync`. */
interface AudioSpeakOptions {
    /**
     * Optional platform voice name.
     * @since 1.14
     */
    voice?: string;
    /**
     * Speech rate multiplier (1.0 is normal speed).
     * @since 1.14
     */
    rate?: number;
}

/** Options for `Audio.PlayFileAsync` and `Audio.PlayBytesAsync`. */
interface AudioPlayOptions {
    /**
     * Audio gain in `[0, 1]`. Defaults to 1.
     * @since 1.14
     */
    volume?: number;
}

/** An installed OS text-to-speech voice returned by `Audio.VoicesAsync`. */
interface AudioVoice {
    /**
     * Platform voice identifier accepted by `Audio.SpeakAsync`.
     * @since 1.15
     */
    id: string;
    /**
     * Human-readable voice name.
     * @since 1.15
     */
    name: string;
    /**
     * Voice locale tag, such as `en-US` or `en_US`.
     * @since 1.15
     */
    locale: string;
}

/** An audio capture device returned by `Audio.ListInputDevicesAsync`. */
interface AudioInputDevice {
    /**
     * Device identifier accepted by `Audio.StartCaptureAsync`.
     * @since 1.15
     */
    id: string;
    /**
     * Human-readable microphone name.
     * @since 1.15
     */
    name: string;
    /**
     * Whether this is the system default input device.
     * @since 1.15
     */
    isDefault: boolean;
}

/** Options for `Audio.StartCaptureAsync`. */
interface AudioCaptureOptions {
    /**
     * Optional input device id from `Audio.ListInputDevicesAsync`. Defaults to the system default microphone.
     * @since 1.15
     */
    deviceId?: string;
    /**
     * Target sample rate in Hz (clamped to 8000..48000). Defaults to 16000.
     * @since 1.15
     */
    sampleRate?: number;
    /**
     * Target channel count (1 mono or 2 stereo). Defaults to 1.
     * @since 1.15
     */
    channels?: number;
    /**
     * Output buffer encoding (`wav` or `pcm16`). Defaults to `wav`.
     * @since 1.15
     */
    format?: AudioCaptureFormat;
    /**
     * Maximum recording duration in seconds (clamped to 1..600). Defaults to 120.
     * @since 1.15
     */
    maxSeconds?: number;
}

/** An active microphone capture supervised by the host. Stopped and reaped automatically when the owning plugin reloads or stops. */
interface AudioCaptureHandle {
    /**
     * Stops capturing and returns the recorded audio bytes in the requested format (`wav` or `pcm16`). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    StopAsync(): Promise<Uint8Array>;
    /**
     * Cancels capturing immediately and discards recorded samples.
     * @since 1.15
     */
    Cancel(): void;
    /**
     * Whether the microphone is actively recording.
     * @since 1.15
     */
    Recording(): boolean;
    /**
     * Live normalized RMS input level in `[0, 1]`, throttled for VU meters.
     * @since 1.15
     */
    readonly Level: Signal<[number]>;
}

/** An image read from the system clipboard into the plugin's `Images` store. */
interface ClipboardImageResult {
    /** Handle in the plugin's `Images` store. */
    image: ImageId;
    /** Image width in pixels. */
    width: number;
    /** Image height in pixels. */
    height: number;
}

/** A credential prompt from a child process. */
interface AskpassPrompt {
    /** Its id within the listener, as `Cleared` names it. */
    readonly Id: string;
    /** What the process asks. */
    readonly Prompt: string;
    /** The answer is a password. False for a yes/no question, such as trusting a host's key. */
    readonly Secret: boolean;
    /** Answers it. `null | undefined` cancels. */
    Respond(answer?: string): void;
}

/** A loopback endpoint that turns `SSH_ASKPASS` prompts into signals. */
interface AskpassListener {
    /** Environment variables to give the child process. */
    readonly Env: Record<string, string>;
    /** Fires with each prompt, one at a time. */
    readonly Prompted: Signal<[AskpassPrompt]>;
    /** Fires with a prompt's id once it ends: answered, cancelled, or its process stopped asking. */
    readonly Cleared: Signal<[string]>;
    /** Stops listening. */
    Close(): void;
}

/** One line of the plugin console. */
interface ConsoleLine {
    /** The plugin that wrote it. */
    plugin: string;
    /** How serious it is. */
    level: ConsoleLevel;
    /** What it says. An error's traceback follows its first line. */
    message: string;
    /** The `.js` file the message names, such as `init.js`. */
    file?: string;
    /** The line in `file`. */
    line?: number;
    /** A `file://` link to that line, when the plugin runs from a folder. */
    href?: string;
    /** How many times it was written in a row. */
    count: number;
}

/** What `Console.Eval` gave back. */
interface ConsoleEvalResult {
    /** It ran without an error. */
    ok: boolean;
    /** Its value as text. */
    value?: string;
    /** The error it raised. */
    error?: string;
}

/** A plugin's live costs. */
interface PluginMetrics {
    /** JavaScript heap in KB. */
    memoryKb: number;
    /** The last render's cost in microseconds. */
    renderUs: number;
    /** Share of memo lookups that reused their subtree, 0 to 1. */
    memoHitRate: number;
}

/** A command's slash form in the composer. */
interface CommandSlash {
    /** The name after the slash, such as `open` for `/open`. */
    name: string;
    /** The text after the name goes to `run`. */
    arguments?: boolean;
    /** Lists the entry right after the slash entry with this name. */
    after?: string;
}

/** A command in the palette, with an optional keybind and slash command. Published as `<plugin>.<id>`. Desktop's plugin API calls it `Command`. */
interface CommandSpec {
    /** Its id within the plugin. */
    id: string;
    /** The palette label. */
    title: string;
    /** The palette's second line. */
    description?: string;
    /** More words the palette matches, separated by spaces. */
    keywords?: string;
    /** The palette category. */
    group?: string;
    /**
     * Palette order, ascending. Commands without an order are listed after ordered commands.
     * @since 1.5
     */
    order?: number;
    /** The Settings › Shortcuts section. Defaults to `general`. */
    section?: CommandSection;
    /** The default keybind, such as `"mod+shift+t"`. */
    bind?: string;
    /**
     * The id of the command whose keybind this one shares, such as `"tab.close"`: Settings > Shortcuts lists that one and leaves this one out, unless the user has bound this one itself (Desktop's `follows`).
     * @since 1.7
     */
    follows?: string;
    /** Also offers it as a slash command. */
    slash?: CommandSlash;
    /** Keeps it out of the palette. The keybind still works. A function makes it reactive: the host calls it as it lists commands, and again only once something it read changes. Keep it cheap and synchronous. */
    hidden?: boolean | (() => boolean);
    /** Also lists it under Suggested. */
    suggested?: boolean;
    /** Lists it when the palette opens without a query. */
    featured?: boolean;
    /** False takes it out of the palette and the slash list and turns its keybind off, and `Commands.Run` declines it. Defaults to true. A function makes it reactive, as Desktop's command accessor is: the host calls it as it lists commands or matches a key, and again only once something it read changes (`Layout.Narrow`, the routed session, a store value). Keep it cheap and synchronous. */
    enabled?: boolean | (() => boolean);
    /** The keybind also fires while a text field has focus. */
    editable?: boolean;
    /** Offered only while a session is open. */
    requiresSession?: boolean;
    /** Runs it (may be `async`). `input` is the slash command's arguments. Return `false` synchronously to decline the key, so it reaches its target; any other return handles it. */
    run: (input?: string) => any;
}

/** What a panel's render receives. */
interface PanelProps {
    /** The routed session. */
    sessionId: string;
    /** Its workspace folder. */
    directory: string;
    /** An instance panel's tab. */
    instance?: string;
    /** The tab is selected. */
    active: boolean;
    /** Where it renders. */
    placement: "side" | "mobile";
    /** In `onFocus`: the selection came back with a restored strip rather than from the user. */
    restored?: boolean;
    /** The pane's width in points: lay out for it as a container query would. */
    width: number;
    /** The pane's height in points. */
    height: number;
    /** In a narrow window's More drawer, the nested view this panel opened there with `Layout.OpenDrawerView`: its `data`. `null | undefined` while the drawer shows the panel's own view. */
    drawer?: Record<string, any>;
    /**
     * The actual native pane for a desktop panel render, after tab placement. Omitted on mobile and in lifecycle callbacks when placement is unknown. Distinct from PanelSpec.pane and PanelProps.placement.
     * @since 1.16
     */
    pane?: ResolvedPanelPane;
    /**
     * True when the native pane is currently displaying this panel under its transient compact (tape) size override.
     * @since 1.16
     */
    compact?: boolean;
}

/** What a panel's `label` render receives. */
interface PanelTabLabelProps {
    /** The routed session. */
    sessionId: string;
    /** An instance panel's tab. */
    instance?: string;
    /** The tab is selected. */
    active: boolean;
    /** The tab is the replaceable preview tab. */
    preview: boolean;
}

/** One tab an instance panel lists. */
interface PanelTab {
    /** The instance id. */
    instance: string;
    /** The accessible name, and the label without a `label` render. */
    title: string;
    /** Listed before every other tab, never closed or dragged. */
    pinned?: boolean;
    /** Struck through, such as a deleted file. */
    missing?: boolean;
    /** The workspace file the tab shows. */
    file?: string;
    /** Its icon, instead of the panel's. A tab showing `file` defaults to the file's type icon. */
    icon?: IconName;
    /** A launcher tab: the next preview replaces it, and closing it keeps nothing in Recently closed. */
    transient?: boolean;
    /** Drags between panes. Defaults to true. */
    draggable?: boolean;
    /** Selected when the selected tab closes. */
    fallback?: boolean;
    /** Listed but not drawn in the strip: it holds a restored selection until the panel can show it. */
    hidden?: boolean;
}

/** What Recently closed lists for a panel's closed tab. */
interface ClosedTab {
    /** Its title, instead of the tab's. */
    title?: string;
    /** Its icon. */
    icon?: IconName;
    /** Muted text after its title, such as a page's host. */
    detail?: string;
    /** What `restore` gets back, such as a page's address. */
    data?: string;
}

/** A panel's view in a narrow window (below 768 points), where the side region folds into a Session / More switcher. Its render gets `placement` `"mobile"`. Desktop's plugin API calls it `MobileView`. */
interface PanelMobileView {
    /** Its label in the switcher or the More drawer. */
    title: string;
    /** Views list in ascending order. */
    order: number;
    /** Where it is offered: a switcher tab, a More row that replaces the conversation, or a More row that opens in the drawer. */
    kind: PanelMobileKind;
    /** Its icon in the More drawer. */
    icon?: IconName;
    /** Once shown, it stays mounted while another view shows. Defaults to false: it mounts each time it is shown. */
    cached?: boolean;
}

/** A panel: tabs in a session's side region. Desktop's plugin API calls it `Panel`. */
interface PanelSpec {
    /** Its id within the plugin. */
    id: string;
    /** Its tab and launcher title. */
    title: string;
    /** The launcher card's second line. */
    description?: string;
    /** Its icon. */
    icon?: IconName;
    /** Launcher order, ascending. */
    order?: number;
    /** Asks for the wider session minimum while open. */
    wide?: boolean;
    /** A width of its own for the side region, in points. */
    width?: number;
    /** Its tabs are not restored. */
    transient?: boolean;
    /** Offered in the + menu and the New tab view. Defaults to true. */
    launcher?: boolean;
    /** Its tab sits at the front of the strip. */
    first?: boolean;
    /** Its tab is selected when the selected tab closes. */
    fallback?: boolean;
    /** Its view in a narrow window: a switcher tab or a More drawer row. Without one, a narrow window doesn't offer it. */
    mobile?: PanelMobileView;
    /** False withdraws the panel: no tab, launcher or narrow view. Defaults to true. A function offers it per session, as Desktop's panel accessor does (`session.project` for Session details): the host calls it with the routed session as it lists panels, and again only once something it read changes. Keep it cheap and synchronous. */
    enabled?: boolean | ((sessionId: string) => boolean);
    /** The pane a new tab opens in beside none of the plugin's others. Defaults to `side`. */
    pane?: PanelPane;
    /** What Recently closed lists for its closed tab. */
    closed?: ClosedTab;
    /** Asks for the wider session minimum while it returns true. Read on every layout: keep it cheap and synchronous. */
    isWide?: () => boolean;
    /** Its tab's title in a session, instead of `title`, such as a count that changes. Keep it cheap and synchronous. */
    tabTitle?: (sessionId: string) => string;
    /** Makes it an instance panel: lists the session's tabs from the stored instance ids in `open`. A tab's key is `<plugin>:<instance>`; a panel without `list` has one tab, `<plugin>:<id>`. */
    list?: (sessionId: string, open: string[]) => PanelTab[];
    /** Draws a tab's content. */
    render: (view: View, props: PanelProps) => UiNode | null | undefined;
    /** Draws the tab's label in the strip, instead of its icon and title. */
    label?: (view: View, props: PanelTabLabelProps) => UiNode | null | undefined;
    /** Runs after the tab leaves the strip. */
    onClose?: (props: PanelProps) => void;
    /** Runs as the tab becomes selected. */
    onFocus?: (props: PanelProps) => void;
    /** What Recently closed keeps of a tab as it closes, instead of `closed`; `null | undefined` keeps nothing. Keep it cheap and synchronous. */
    closedTab?: (props: PanelProps) => ClosedTab | null | undefined;
    /** Brings a tab back from Recently closed with its `ClosedTab.data`. Without it, the tab's key opens again. */
    restore?: (props: PanelProps, data?: string) => void;
}

/** A row in Settings › Plugins, under this plugin. */
interface SettingSpec {
    /** Its search id. */
    id: string;
    /** The row's title. */
    title: string;
    /** A line under the title. */
    description?: string;
    /** More words settings search matches. */
    keywords?: string;
    /** Draws the row's control. */
    render: (view: View) => UiNode | null | undefined;
}

/** A settings search entry, indexed without drawing the page. */
interface SettingEntry {
    /** The `ui.settingsRow` id search reveals. */
    id: string;
    /** The title in search results. */
    title: string;
    /** Its second line. */
    description?: string;
    /** More words search matches. */
    keywords?: string;
}

/** What a settings page's render receives. */
interface SettingsPageProps {
    /** The entry id settings search is revealing. */
    target?: string;
}

/** A settings page, or a section on a host page. Desktop's plugin API calls it `SettingsPage`. */
interface SettingsPageSpec {
    /** The page's id, also for `Layout.OpenSettings`. */
    id: string;
    /** Its navigation label. */
    title: string;
    /** The line under the page's title. A section on a host page has none. */
    description?: string;
    /** Its navigation icon. */
    icon?: IconName;
    /** Adds a section to this host page instead of a page of its own. */
    page?: HostSettingsPage;
    /** Lists the page in the About group, such as release notes. */
    about?: boolean;
    /** Search entries. */
    entries?: SettingEntry[];
    /** Draws the page or section. */
    render: (view: View, props: SettingsPageProps) => UiNode | null | undefined;
    /** Draws controls at the end of the page's header, such as a link out. */
    renderActions?: (view: View) => UiNode | null | undefined;
}

/** Message context passed as the second argument to `session.message` menu item callbacks (`when`, `enabled`, `run`). */
interface MessageMenuContext {
    /**
     * The session id.
     * @since 1.14
     */
    sessionId: string;
    /**
     * The message id.
     * @since 1.14
     */
    messageId: string;
    /**
     * The message role (`"user"` or `"assistant"`).
     * @since 1.14
     */
    role: string;
    /**
     * The message's plain text body.
     * @since 1.14
     */
    text: string;
}

interface MenuItemSpecBase {
    /** Its id within the plugin. */
    id: string;
    /** Its label. */
    title: string;
    /** Ascending order. */
    order?: number;
    /** Optional icon. */
    icon?: IconName;
}

interface SessionPanelMenuItemSpec extends MenuItemSpecBase {
    menu: "session.panel";
    keybind?: string;
    description?: string;
    primary?: boolean;
    when?: (sessionId: string) => boolean | null | undefined;
    opened?: (sessionId: string) => boolean | null | undefined;
    detail?: (sessionId: string) => string | null | undefined;
    enabled?: (sessionId: string) => boolean | null | undefined;
    hover?: (sessionId: string) => void;
    run: (sessionId?: string) => void;
}

interface ServerAddMenuItemSpec extends MenuItemSpecBase {
    menu: "server.add";
    when?: () => boolean | null | undefined;
    enabled?: () => boolean | null | undefined;
    run: () => void;
}

interface ServerRowMenuItemSpec extends MenuItemSpecBase {
    menu: "server.row";
    when?: (serverKey: string) => boolean | null | undefined;
    enabled?: (serverKey: string) => boolean | null | undefined;
    run: (serverKey: string) => void;
}

interface SessionMessageMenuItemSpec extends MenuItemSpecBase {
    menu: "session.message";
    when?: (messageId: string, context?: MessageMenuContext) => boolean | null | undefined;
    enabled?: (messageId: string, context?: MessageMenuContext) => boolean | null | undefined;
    run: (messageId: string, context?: MessageMenuContext) => void;
}

interface SessionRowMenuItemSpec extends MenuItemSpecBase {
    menu: "session.row";
    when?: (sessionId: string) => boolean | null | undefined;
    enabled?: (sessionId: string) => boolean | null | undefined;
    run: (sessionId: string) => void;
}

interface ComposerAddMenuItemSpec extends MenuItemSpecBase {
    menu: "composer.add";
    when?: () => boolean | null | undefined;
    enabled?: () => boolean | null | undefined;
    run: () => void;
}

/** An item of a host menu. Desktop's plugin API calls it `MenuItem`. */
type MenuItemSpec = SessionPanelMenuItemSpec | ServerAddMenuItemSpec | ServerRowMenuItemSpec | SessionMessageMenuItemSpec | SessionRowMenuItemSpec | ComposerAddMenuItemSpec;

/** An item of the app menu bar. Desktop's plugin API calls it `MenubarItem`. */
interface MenubarItemSpec {
    /** The submenu. */
    menu: MenubarMenu;
    /** Its id within the plugin. */
    id: string;
    /** Its label. */
    label: string;
    /** Ascending order. */
    order?: number;
    /**
     * Optional sibling item id placement hint within the submenu.
     * @since 1.15
     */
    after?: string;
    /** Its accelerator, such as `"mod+,"`. */
    bind?: string;
    /** False shows it disabled. A function makes it dynamic: the host calls it when refreshing or opening the menu. */
    enabled?: boolean | (() => boolean);
    /** Runs it. */
    run: () => void;
}

/** Opens local links it matches. The matching handler with the highest priority wins. Desktop's plugin API calls it `LinkHandler`. */
interface LinkHandlerSpec {
    /** Its id within the plugin. */
    id: string;
    /** Higher wins. Defaults to 0. */
    priority?: number;
    /** Whether it opens the link. Must be synchronous. */
    match: (link: Link) => boolean;
    /** Opens a link `match` accepted. */
    open: (link: Link) => void;
    /** Whether the target exists, so text renders as a link. It must not read file contents. */
    exists?: (link: Link) => boolean;
}

/** What a titlebar item shows. */
interface TitlebarItemView {
    /** The visible label. */
    label: string;
    /** The accessible name, when it differs from the label. */
    title?: string;
    /** Its icon. Defaults to a download arrow. */
    icon?: IconName;
    /** Shows a spinner and disables it. */
    busy?: boolean;
    /** Shows it pressed. */
    pressed?: boolean;
}

/** Current window route reported by `App.Route()` and `App.RouteChanged`. */
interface RouteInfo {
    /**
     * One of `"home"`, `"draft"`, `"session"`, `"automations"`, or `"settings"`.
     * @since 1.22
     */
    kind: string;
    /**
     * Active server key, when applicable.
     * @since 1.22
     */
    server?: string;
    /**
     * Active session id on `"session"` route.
     * @since 1.22
     */
    sessionId?: string;
    /**
     * Workspace directory, when applicable.
     * @since 1.22
     */
    directory?: string;
    /**
     * Active settings page id when `kind` is `"settings"`.
     * @since 1.22
     */
    settingsPage?: string;
}

/** Ownership annotation set via `Sessions.SetOwner(sessionId, spec)`. */
interface SessionOwnerSpec {
    /**
     * Hide this session from the sidebar session/tab list while owned.
     * @since 1.22
     */
    hideFromList?: boolean;
    /**
     * Optional custom icon name stored with ownership metadata for future sidebar icon rendering.
     * @since 1.22
     */
    icon?: IconName;
    /**
     * Optional short badge label for owned session rows.
     * @since 1.22
     */
    badge?: string;
}

/** Payload fired by `Composer.Submitted` when a prompt is submitted. */
interface ComposerSubmittedEvent {
    /**
     * Target session id, if submitting inside a session.
     * @since 1.22
     */
    sessionId?: string;
    /**
     * Workspace directory of the composer.
     * @since 1.22
     */
    directory?: string;
    /**
     * Submit mode (`"default"`, `"alternate"`, `"in-place"`, or `"queue-first"`).
     * @since 1.22
     */
    mode: string;
}

/** Context passed to `MentionProviderSpec.query`. */
interface MentionProviderContext {
    /**
     * Active session id, if any.
     * @since 1.22
     */
    sessionId?: string;
    /**
     * Active composer workspace directory, if any.
     * @since 1.22
     */
    directory?: string;
}

/** One suggestion returned by `MentionProviderSpec.query`. */
interface MentionItem {
    /**
     * Stable id within the provider.
     * @since 1.22
     */
    id: string;
    /**
     * Primary display label.
     * @since 1.22
     */
    label: string;
    /**
     * Optional muted secondary detail.
     * @since 1.22
     */
    description?: string;
    /**
     * Text inserted into the composer (defaults to `@<label>`).
     * @since 1.22
     */
    text?: string;
    /**
     * Optional structured note automatically attached on selection.
     * @since 1.22
     */
    note?: string;
}

/** Custom `@` mention provider registered with `ctx.AddMentionProvider`. */
interface MentionProviderSpec {
    /**
     * Provider id within the plugin.
     * @since 1.22
     */
    id: string;
    /**
     * Human-readable provider label.
     * @since 1.22
     */
    label: string;
    /**
     * Optional icon name.
     * @since 1.22
     */
    icon?: IconName;
    /**
     * Optional trigger prefix (e.g. `"pr:"`).
     * @since 1.22
     */
    prefix?: string;
    /**
     * Synchronous callback returning matching items. Combined output is capped at 32 items aggregate across all providers, with a 500 ms inter-callback time budget and a 500 ms context-keyed TTL cache.
     * @since 1.22
     */
    query: (text: string, context: MentionProviderContext) => MentionItem[];
}

/** A pill at the titlebar's end. Desktop's plugin API calls it `TitlebarItem`. */
interface TitlebarItemSpec {
    /** Its id within the plugin. */
    id: string;
    /** What it shows, or `null | undefined` to hide it. Called again after `Contribution.Refresh` and after any signal the plugin fires. */
    show: () => TitlebarItemView | null | undefined;
    /** Runs when the user clicks it. */
    run?: () => void;
    /**
     * When true, keep this item in the top titlebar even in Side-Tabs layout instead of moving it to the sidebar footer.
     * @since 1.22
     */
    alwaysInTitlebar?: boolean;
}

/** What a composer pill receives. */
interface ComposerPillProps {
    /** The session whose composer it sits above. */
    sessionId: string;
    /** Its workspace folder. */
    directory: string;
}

/** One row of the menu a composer pill opens. */
interface ComposerPillRow {
    /** Its id within the pill. */
    id: string;
    /** Its text. */
    label: string;
    /** Its icon. */
    icon?: IconName;
    /** Colors its icon. */
    tone?: Tone;
    /** Muted text at its end. */
    detail?: string;
    /** Runs when the user picks it. */
    run?: () => void;
}

/** What a composer pill shows above one session's composer. */
interface ComposerPillView {
    /** The capsule's text. */
    label: string;
    /** The capsule's icon. */
    icon?: IconName;
    /** Colors the icon. */
    tone?: Tone;
    /** The accessible name, when it differs from `label`. It names the popover `renderMenu` fills, which has no heading of the host's. */
    title?: string;
    /** The menu it opens, when the pill has no `renderMenu`. */
    rows?: ComposerPillRow[];
}

/** A pill in the row above a session's composer. Desktop's plugin API calls it `ComposerPill`. */
interface ComposerPillSpec {
    /** Its id within the plugin. */
    id: string;
    /** Ascending order among plugin pills. */
    order?: number;
    /** What it shows above this session's composer, or `null | undefined` for nothing. Must be synchronous. */
    show: (props: ComposerPillProps) => ComposerPillView | null | undefined;
    /** Content for the popover the pill opens. The host owns the capsule and the popover's frame (its width, a 4 pt inset, placement, focus and dismissal); everything inside, any heading included, is yours. */
    renderMenu?: (view: View, props: ComposerPillProps) => UiNode | null | undefined;
    /** Runs on a click when the pill has no menu. */
    run?: (props: ComposerPillProps) => void;
}

/** One complete fenced code block. */
interface CodeBlockProps {
    /** The source between the fences. */
    code: string;
    /** The fence's language, lowercased. Empty when it has none. */
    language: string;
    /** The session that shows it. */
    sessionId?: string;
    /** The reply it is in still streams: the block may grow, and may not be closed yet. */
    streaming?: boolean;
}

/** Renders the fenced code blocks of some languages as your own UI. Desktop's plugin API calls it `CodeBlock`. */
interface CodeBlockSpec {
    /** Its id within the plugin. */
    id: string;
    /** The languages it renders. The host resolves no aliases. */
    languages: string[];
    /** Draws a block. Return `null | undefined` to keep the highlighted code. */
    render: (view: View, props: CodeBlockProps) => UiNode | null | undefined;
}

/** A button beside a code block's Copy button. Desktop's plugin API calls it `CodeBlockAction`. */
interface CodeBlockActionSpec {
    /** Its id within the plugin. */
    id: string;
    /** The languages whose blocks show it. */
    languages: string[];
    /** Its icon. */
    icon: IconName;
    /** Its accessible name and tooltip. */
    title: string;
    /** Ascending order, before Copy. */
    order?: number;
    /** Runs on a click. */
    run: (props: CodeBlockProps) => void;
}

/** What a slot's render receives. */
interface SlotProps {
    /** Session slots: the session. */
    sessionId?: string;
    /** Session slots: its workspace folder. */
    directory?: string;
    /** `session.header`: the timeline is on screen. */
    active?: boolean;
    /** `session.header`: the title needs the room, so draw the compact form. */
    compact?: boolean;
    /** `session.location.menu`: the menu is open. */
    shown?: boolean;
    /** New tab slots: the pane (`side`, `split`, or `bottom`). */
    pane?: string;
    /** New tab, `window.bottom`, and `window.right` slots: the available width in points. */
    width?: number;
    /**
     * `window.bottom` and `window.right` slots: the available height in points.
     * @since 1.17
     */
    height?: number;
    /** New tab slots: incremented when the user explicitly asked for this New tab, so its first field takes focus once. */
    focusToken?: number;
    /**
     * Home, draft, sidebar, and overlay slots: the active server key.
     * @since 1.14
     */
    server?: string;
    /**
     * `session.message.footer` and `session.message.menu`: the message id.
     * @since 1.14
     */
    messageId?: string;
    /**
     * `session.message.footer`: the model id that produced the turn.
     * @since 1.14
     */
    model?: string;
    /**
     * `session.message.footer`: the provider id that produced the turn.
     * @since 1.14
     */
    provider?: string;
    /**
     * `session.message.footer`: input tokens consumed by the turn.
     * @since 1.14
     */
    inputTokens?: number;
    /**
     * `session.message.footer`: output tokens produced by the turn.
     * @since 1.14
     */
    outputTokens?: number;
    /**
     * `session.message.footer`: reasoning tokens produced by the turn.
     * @since 1.14
     */
    reasoningTokens?: number;
    /**
     * `session.message.footer`: cache-read tokens for the turn.
     * @since 1.14
     */
    cacheReadTokens?: number;
    /**
     * `session.message.footer`: cache-write tokens for the turn.
     * @since 1.14
     */
    cacheWriteTokens?: number;
    /**
     * `session.message.footer`: total USD cost of the turn.
     * @since 1.14
     */
    cost?: number;
    /**
     * `session.message.footer`: number of assistant steps in the turn.
     * @since 1.14
     */
    steps?: number;
    /**
     * `session.message.footer`: true when the turn has finished.
     * @since 1.14
     */
    completed?: boolean;
    /**
     * `session.message.menu`: the message role (`"user"` or `"assistant"`).
     * @since 1.14
     */
    role?: string;
    /**
     * `session.message.menu`: the message's plain text body.
     * @since 1.14
     */
    text?: string;
    /**
     * `composer.before`: true when rendered on the draft (new-session) route.
     * @since 1.22
     */
    draft?: boolean;
}

interface WindowEdgeSlotProps { server?: string; directory?: string; sessionId?: string; width?: number; height?: number; }
interface WindowOverlaySlotProps { server?: string; directory?: string; sessionId?: string; width?: number; height?: number; }
interface SessionHeaderSlotProps { sessionId?: string; directory?: string; server?: string; active?: boolean; compact?: boolean; }
interface SessionLocationMenuSlotProps { sessionId?: string; directory?: string; server?: string; shown?: boolean; }
interface SessionPanelEndSlotProps { sessionId?: string; directory?: string; server?: string; pane?: string; }
interface SessionPanelNewSlotProps { sessionId?: string; directory?: string; server?: string; pane?: string; width?: number; focusToken?: number; }
interface HomeSlotProps { server?: string; directory?: string; }
interface DraftSlotProps { server?: string; directory?: string; }
interface MessageFooterSlotProps { sessionId: string; messageId: string; model?: string; provider?: string; inputTokens: number; outputTokens: number; reasoningTokens: number; cacheReadTokens: number; cacheWriteTokens: number; cost: number; steps: number; completed: boolean; }
interface MessageMenuSlotProps { sessionId: string; messageId: string; role: string; text: string; }
interface SidebarSlotProps { server?: string; directory?: string; }
interface ComposerBeforeSlotProps { server?: string; directory?: string; sessionId?: string; draft: boolean; }
interface ComposerToolbarSlotProps { server?: string; directory?: string; sessionId?: string; compact: boolean; }

/** Maps each `SlotName` to the narrowed `props` shape passed to `SlotSpec.render`. */
interface SlotPropsMap {
    "window.bottom": WindowEdgeSlotProps;
    "window.right": WindowEdgeSlotProps;
    "session.header": SessionHeaderSlotProps;
    "session.location.menu": SessionLocationMenuSlotProps;
    "session.panel.end": SessionPanelEndSlotProps;
    "session.panel.new": SessionPanelNewSlotProps;
    "session.panel.new.list": SessionPanelNewSlotProps;
    "home.main": HomeSlotProps;
    "new-session.composer.after": DraftSlotProps;
    "session.message.footer": MessageFooterSlotProps;
    "session.message.menu": MessageMenuSlotProps;
    "sidebar.section": SidebarSlotProps;
    "sidebar.header": SidebarSlotProps;
    "sidebar.footer": SidebarSlotProps;
    "window.overlay": WindowOverlaySlotProps;
    "window.top": WindowEdgeSlotProps;
    "composer.before": ComposerBeforeSlotProps;
    "composer.toolbar": ComposerToolbarSlotProps;
    "titlebar.end": WindowEdgeSlotProps;
}

/** Content for one of the shell's slots. Desktop's plugin API calls it `Slot`. */
interface SlotSpec<K extends SlotName = SlotName> {
    /** Its id within the plugin. */
    id: string;
    /** The slot. */
    at: K;
    /** Ascending order. */
    order?: number;
    /** Draws its content, or `null | undefined` for nothing. */
    render: (view: View, props: SlotPropsMap[K]) => UiNode | null | undefined;
}

/** The seed colors a theme variant generates its scales from, as `#RRGGBB` strings. */
interface ThemeSeeds {
    /** The gray scale's base. */
    neutral: string;
    /** The brand and accent color. */
    primary: string;
    /** Success states. */
    success: string;
    /** Warning states. */
    warning: string;
    /** Error states. */
    error: string;
    /** Informational states. */
    info: string;
    /** Links and interactive elements. */
    interactive: string;
    /** Added lines. */
    diffAdd: string;
    /** Deleted lines. */
    diffDelete: string;
}

/** Direct v2 palette colors for a theme variant, as `#RRGGBB` or `#RRGGBBAA` strings. */
interface ThemePalette {
    /**
     * Base neutral surface color.
     * @since 1.15
     */
    neutral: string;
    /**
     * Primary foreground text and icon ink.
     * @since 1.15
     */
    ink: string;
    /**
     * Primary brand and accent color.
     * @since 1.15
     */
    primary: string;
    /**
     * Success status color.
     * @since 1.15
     */
    success: string;
    /**
     * Warning status color.
     * @since 1.15
     */
    warning: string;
    /**
     * Error and danger status color.
     * @since 1.15
     */
    error: string;
    /**
     * Informational status color.
     * @since 1.15
     */
    info: string;
    /**
     * Optional accent override.
     * @since 1.15
     */
    accent?: string;
    /**
     * Optional interactive/link ink override.
     * @since 1.15
     */
    interactive?: string;
    /**
     * Optional diff addition color.
     * @since 1.15
     */
    diffAdd?: string;
    /**
     * Optional diff deletion color.
     * @since 1.15
     */
    diffDelete?: string;
}

/** One color scheme of a theme. */
interface ThemeVariant {
    /** The seed colors. */
    seeds?: ThemeSeeds;
    /**
     * Direct palette colors (alternative or complement to `seeds`).
     * @since 1.15
     */
    palette?: ThemePalette;
    /** Exact values for single tokens of the app's theme file format. */
    overrides?: Record<string, string>;
    /**
     * Exact values for v2 theme tokens.
     * @since 1.15
     */
    v2Overrides?: Record<string, string>;
}

/** A color theme, listed in Settings › Appearance as `<plugin>:<id>`. Desktop's plugin API calls it `Theme`. */
interface ThemeSpec {
    /** Its id within the plugin. */
    id: string;
    /** The name the theme list shows. */
    name: string;
    /** The light scheme. */
    light: ThemeVariant;
    /** The dark scheme. */
    dark: ThemeVariant;
}

/** What a file viewer's render receives. */
interface FileViewerProps {
    /** The file. */
    path: string;
    /** The session that opened it. */
    sessionId?: string;
    /** Its workspace folder. */
    directory: string;
}

/** Shows files with some extensions in the file panel. Desktop's plugin API calls it `FileViewer`. */
interface FileViewerSpec {
    /** Its id within the plugin. */
    id: string;
    /** Its name, such as `"Word document"`. */
    title: string;
    /** The extensions it shows, without the dot. */
    extensions: string[];
    /** Draws the file. */
    render: (view: View, props: FileViewerProps) => UiNode | null | undefined;
}

/** What a server source's row render receives. */
interface ServerRowProps {
    /** The entry's id. */
    id: string;
    /** Its key: `<plugin>:<id>`. */
    key: string;
    /** Its latest health check. */
    health?: ServerHealth;
}

/** What a server source's cover render receives. */
interface ServerCoverProps {
    /** The entry's id. */
    id: string;
    /** Its key: `<plugin>:<id>`. */
    key: string;
    /** The tab it covers: `<server>:<sessionId>` for a session, the draft's id for a draft. */
    tab: string;
    /** The window's page visit: it changes whenever the window shows another page, so a cover can offer something once per visit, as Desktop's SSH cover offers its sign-in. */
    visit: number;
    /** A dialog shows over the window. A cover offers nothing that opens a dialog while one shows. */
    dialog: boolean;
}

/** A source of servers, such as SSH hosts or WSL distributions. Add it in the app half to list entries, and in each window half to draw them: the host runs a window half's `row`, `cover`, `connect`, `reconnect` and `remove`, else the app half's. Desktop's plugin API calls it `Server`. */
interface ServerSourceSpec {
    /** Its id within the plugin. */
    id: string;
    /** Its name in Settings › Servers. */
    title: string;
    /** Ascending order among sources. */
    order?: number;
    /** Draws an entry's connection row in Settings › Servers. Window halves only. */
    row?: (view: View, props: ServerRowProps) => UiNode | null | undefined;
    /** Draws over a session or draft tab of an entry that is not `ready`, such as a disconnected SSH host's Reconnect panel. The tab stays mounted under it. Window halves only. */
    cover?: (view: View, props: ServerCoverProps) => UiNode | null | undefined;
    /** Starts or signs in to an entry that is not ready (may be `async`). Home's Authenticate and a signed-out tab's Sign in run it. Return true once it is ready. The host gives up after 120 seconds. */
    connect?: (id: string) => boolean | Promise<boolean>;
    /** Runs when the event stream of a `managed` entry drops, so the plugin can reach it again, for example through a new tunnel. */
    reconnect?: (id: string) => void;
    /** Runs before the host forgets an entry that Settings › Servers removes. Throw an error to keep the entry. */
    remove?: (id: string) => void;
}

/** A server source a plugin added. */
interface ServerSource {
    /** Replaces its entries. Once `ready`, the list is complete and the host forgets servers it no longer lists. */
    SetEntries(entries: ServerEntry[], ready: boolean): void;
    /** Removes the source. */
    Withdraw(): void;
}

/** What a dialog's render receives. */
interface DialogProps<TData = Record<string, any>> {
    /** What `Dialog.Open` passed. */
    data?: TData;
}

/** A modal dialog, opened with `Dialog.Open`. */
interface DialogSpec<TData = Record<string, any>> {
    /** Its id within the plugin. */
    id: string;
    /** Its heading and accessible name. */
    title?: string;
    /** Its size preset. */
    size?: DialogSize;
    /**
     * Which modal overlay layer the dialog draws in (`"standard"` beneath elevated recovery/server dialogs, or `"elevated"` above them). Defaults to `"elevated"`.
     * @since 1.5
     */
    layer?: DialogLayer;
    /**
     * Corner radius in points. Defaults to 6 for `normal` dialogs and 12 for `tall`, `large` and `x-large`.
     * @since 1.5
     */
    radius?: number;
    /**
     * Hides the scroll bar when a `normal` dialog's content overflows, as Desktop's `dialog-content` does. Defaults to false.
     * @since 1.5
     */
    hideScrollbar?: boolean;
    /** Draws its body inside the host's dialog frame: Desktop's dialog with the overlay elevation. A normal one is as tall as its content on layer-01 with 6-point corners; a tall one is as tall as its content up to its size's height on bg-base with 12-point corners, and what in it may shrink (`shrink: true`, `minH: 0`) gives way once it is that tall; a large or x-large one is its size's height on bg-base with 12-point corners, so its body can fill it (`h: "full"`). */
    render: (view: View, props: DialogProps<TData>) => UiNode | null | undefined;
    /** Runs when Esc or a click outside closes it. */
    onDismiss?: () => void;
}

/** What a popover's render receives. */
interface PopoverProps<TData = Record<string, any>> {
    /** What `Popover.Open` or `ui.flyoutRow` passed. */
    data?: TData;
}

/** Popover content, opened with `Popover.Open` or `ui.flyoutRow`. The host owns placement, focus and dismissal. */
interface PopoverSpec<TData = Record<string, any>> {
    /** Its id within the plugin. */
    id: string;
    /** Its heading and accessible name. */
    title?: string;
    /** Its width in points. */
    width?: number;
    /** Draws its content. */
    render: (view: View, props: PopoverProps<TData>) => UiNode | null | undefined;
}

/** A tool on the app's client MCP server, named `<plugin>_<name>`. Desktop's plugin API calls it `McpTool`. */
interface McpToolSpec<TArgs = Record<string, any>, TResult = any> {
    /** Its name within the plugin. */
    name: string;
    /** What it does, for the model. */
    description: string;
    /** Its arguments' JSON Schema. */
    inputSchema: Record<string, any>;
    /** Runs it, as a task, and returns its result: a string, a plain object sent as JSON, or an `McpImage`. Throw an error to fail. It may be `async` (calling `...Async` methods with `await`): the call answers when it settles, or fails after 30 seconds. */
    call: (args: TArgs, context: McpCallContext) => TResult;
}

/** An MCP tool result with an image: a text part and the image. */
interface McpImage {
    /** The text part, such as JSON metadata. */
    text: string;
    /** The image, base64-encoded. */
    image: string;
    /** Its type, such as `image/png`. */
    mimeType: string;
}

/** Where an MCP tool call comes from. */
interface McpCallContext {
    /** The session whose agent called it. */
    sessionId: string;
    /** That session's workspace folder. */
    directory: string;
    /**
     * The open or routed session in the window handling the call (an ancestor or sibling session when a subagent is not itself open).
     * @since 1.21
     */
    targetSessionId: string;
}

/** A window tab (session or draft). */
interface TabInfo {
    /**
     * The tab's unique id in this window.
     * @since 1.14
     */
    id: string;
    /**
     * Whether the tab holds a session or a draft.
     * @since 1.14
     */
    kind: TabKind;
    /**
     * Its display title.
     * @since 1.14
     */
    title: string;
    /**
     * The server key (`ServerInfo.key`, `local` for the app's own server).
     * @since 1.14
     */
    server: string;
    /**
     * Its workspace folder.
     * @since 1.14
     */
    directory: string;
    /**
     * The session id, or `null | undefined` for a draft tab.
     * @since 1.14
     */
    sessionId?: string;
    /**
     * Whether this tab is currently active in the window.
     * @since 1.14
     */
    active: boolean;
}

/** Which session or draft tab to open with `Tabs.Open`. */
interface TabOpenSpec {
    /**
     * Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's current server.
     * @since 1.14
     */
    server?: string;
    /**
     * Session id to open or focus. When omitted, opens a new draft tab.
     * @since 1.14
     */
    sessionId?: string;
    /**
     * Workspace folder for a new draft tab.
     * @since 1.14
     */
    directory?: string;
    /**
     * Whether to focus the opened tab. Defaults to true.
     * @since 1.14
     */
    focus?: boolean;
}

/** Options for `Server.RequestAsync`, `Server.PairAsync`, and `Server.RpcAsync`. */
interface ServerRequestOptions {
    /**
     * Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's active server.
     * @since 1.14
     */
    server?: string;
    /**
     * Optional workspace directory scope sent as the request location.
     * @since 1.15
     */
    directory?: string;
    /**
     * Optional extra HTTP request headers (authorization and hop-by-hop headers are ignored).
     * @since 1.15
     */
    headers?: Record<string, string>;
    /**
     * Optional request timeout in seconds, clamped to 1..300.
     * @since 1.15
     */
    timeout?: number;
}

/** Options for `Server.Resource`. */
interface ServerResourceOptions {
    /**
     * Target server key (`ServerInfo.key`, `local` for the app's own server). Defaults to the window's active server.
     * @since 1.14
     */
    server?: string;
}

/** Options for `Server.OnEvent`. */
interface ServerEventOptions {
    /**
     * Filter events to this server key (`ServerInfo.key`, `local` for the app's own server, or `*` for all connected servers). When omitted, only events from the window's active server fire.
     * @since 1.14
     */
    server?: string;
    /**
     * When true (and `server` is omitted), deliver events from all connected servers (`server: "*"`).
     * @since 1.22
     */
    allServers?: boolean;
}

/** Options for `Sessions.List`. */
interface SessionListOptions {
    /**
     * Filter to sessions on this server key (`ServerInfo.key`, `local` for the app's own server, or `*` for all connected servers). Defaults to the active server.
     * @since 1.14
     */
    server?: string;
    /**
     * Filter to sessions in this workspace folder.
     * @since 1.14
     */
    directory?: string;
}

/** A quote card attached to the active composer with `Composer.AttachQuote`. */
interface ComposerQuoteSpec {
    /**
     * The quoted text.
     * @since 1.14
     */
    text: string;
    /**
     * Optional label shown on the quote card.
     * @since 1.14
     */
    label?: string;
    /**
     * Optional source name read by the model.
     * @since 1.14
     */
    source?: string;
    /**
     * Optional source message id.
     * @since 1.14
     */
    messageId?: string;
    /**
     * Whether to focus the composer after attaching. Defaults to true.
     * @since 1.14
     */
    focus?: boolean;
}

/** Options for `Dialog.ConfirmAsync`. */
interface DialogConfirmSpec {
    /**
     * The dialog heading.
     * @since 1.14
     */
    title: string;
    /**
     * Optional body text.
     * @since 1.14
     */
    body?: string;
    /**
     * Label for the confirm button. Defaults to Confirm.
     * @since 1.14
     */
    confirmLabel?: string;
    /**
     * Label for the cancel button. Defaults to Cancel.
     * @since 1.14
     */
    cancelLabel?: string;
    /**
     * Styles the confirm button as destructive.
     * @since 1.14
     */
    destructive?: boolean;
}

/** Options for `Dialog.AlertAsync`. */
interface DialogAlertSpec {
    /**
     * The dialog heading.
     * @since 1.14
     */
    title: string;
    /**
     * Optional body text.
     * @since 1.14
     */
    body?: string;
    /**
     * Label for the acknowledgement button. Defaults to OK.
     * @since 1.14
     */
    okLabel?: string;
}

/** Options for `Dialog.PromptAsync`. */
interface DialogPromptSpec {
    /**
     * The dialog heading.
     * @since 1.14
     */
    title: string;
    /**
     * Optional body text.
     * @since 1.14
     */
    body?: string;
    /**
     * Initial text in the input field.
     * @since 1.14
     */
    initial?: string;
    /**
     * Placeholder text when the field is empty.
     * @since 1.14
     */
    placeholder?: string;
    /**
     * Label for the confirm button. Defaults to OK.
     * @since 1.14
     */
    confirmLabel?: string;
    /**
     * Label for the cancel button. Defaults to Cancel.
     * @since 1.14
     */
    cancelLabel?: string;
    /**
     * Masks entered characters for passwords, tokens, and secrets.
     * @since 1.15
     */
    secret?: boolean;
}

/** One choice in `Dialog.SelectAsync`. */
interface DialogSelectOption {
    /**
     * The value returned when picked.
     * @since 1.14
     */
    value: string;
    /**
     * The primary label.
     * @since 1.14
     */
    label: string;
    /**
     * Optional secondary description.
     * @since 1.14
     */
    description?: string;
    /**
     * Optional group heading shown above contiguous options with the same group.
     * @since 1.15
     */
    group?: string;
}

/** Options for `Dialog.SelectAsync`. */
interface DialogSelectSpec {
    /**
     * The dialog heading.
     * @since 1.14
     */
    title: string;
    /**
     * Optional body text.
     * @since 1.14
     */
    body?: string;
    /**
     * The choices to present.
     * @since 1.14
     */
    options: DialogSelectOption[];
    /**
     * Initially selected option value.
     * @since 1.14
     */
    value?: string;
    /**
     * Optional filter input placeholder; shows a live search box above the options list when set.
     * @since 1.15
     */
    placeholder?: string;
}

/** Read-only summary of a session's workspace changes. */
interface DiffSummary {
    /**
     * The session whose changes are reported, or `null | undefined` when no session is active.
     * @since 1.14
     */
    sessionId?: string;
    /**
     * How the change read stands.
     * @since 1.14
     */
    status: DiffStatus;
    /**
     * What the diff compares.
     * @since 1.14
     */
    source: DiffSource;
    /**
     * Number of changed files.
     * @since 1.14
     */
    files: number;
    /**
     * Total added lines.
     * @since 1.14
     */
    added: number;
    /**
     * Total removed lines.
     * @since 1.14
     */
    removed: number;
    /**
     * Whether any changed files exist.
     * @since 1.14
     */
    dirty: boolean;
}

/** An active selection range: 0-based UTF-8 byte offsets for `Editor.Selection`/`SetSelection`, and 0-based UTF-16 code-unit offsets for `Editor.SelectionUtf16`/`SetSelectionUtf16` and `Composer.Selection`/`SetSelection`. */
interface EditorSelection {
    /**
     * 0-based start UTF-8 byte offset (inclusive).
     * @since 1.14
     */
    start: number;
    /**
     * 0-based end UTF-8 byte offset (exclusive).
     * @since 1.14
     */
    stop: number;
}

/** Options for `WebSocket.Connect`. */
interface WsConnectOptions {
    /**
     * Additional HTTP headers sent on the upgrade handshake.
     * @since 1.14
     */
    headers?: Record<string, string>;
    /**
     * WebSocket subprotocols requested via `Sec-WebSocket-Protocol`.
     * @since 1.14
     */
    protocols?: string[];
}

/** A frame received on a `WebSocketHandle`. */
interface WsMessage {
    /**
     * UTF-8 payload when `binary` is false.
     * @since 1.14
     */
    text?: string;
    /**
     * Raw payload bytes when `binary` is true.
     * @since 1.14
     */
    bytes?: Uint8Array;
    /**
     * True for a binary frame, false for a text frame.
     * @since 1.14
     */
    binary: boolean;
}

/** Close details fired by `WebSocketHandle.Closed`. */
interface WsClosed {
    /**
     * WebSocket close status code (e.g. 1000 for normal closure, 1006 for abnormal close).
     * @since 1.14
     */
    code: number;
    /**
     * Close reason text, if any.
     * @since 1.14
     */
    reason: string;
}

/** Error details fired by `WebSocketHandle.Error`. */
interface WsError {
    /**
     * Human-readable error description.
     * @since 1.14
     */
    message: string;
}

/** A live client WebSocket connection supervised by the host. Automatically closed when the owning plugin half reloads or stops. */
interface WebSocketHandle {
    /**
     * Queues a text frame (for a string) or binary frame (for a `Uint8Array`). Returns false when closing, closed, or full.
     * @since 1.14
     */
    Send(data: string | Uint8Array): boolean;
    /**
     * Initiates a clean WebSocket close handshake (defaults to code 1000).
     * @since 1.14
     */
    Close(code?: number, reason?: string): void;
    /**
     * The connection's current lifecycle phase.
     * @since 1.14
     */
    State(): WsState;
    /**
     * Fires once when the WebSocket handshake completes.
     * @since 1.14
     */
    readonly Opened: Signal<[]>;
    /**
     * Fires for each incoming text or binary frame.
     * @since 1.14
     */
    readonly Message: Signal<[WsMessage]>;
    /**
     * Fires once when the connection closes.
     * @since 1.14
     */
    readonly Closed: Signal<[WsClosed]>;
    /**
     * Fires when a connection or transport error occurs.
     * @since 1.14
     */
    readonly Error: Signal<[WsError]>;
}

/** Options for `Workspace.WriteFileAsync`. */
interface WriteFileOptions {
    /**
     * Create missing parent directories inside the workspace before writing.
     * @since 1.14
     */
    createDirs?: boolean;
}

/** Outcome of `Workspace.WriteFileAsync`. */
interface WriteFileResult {
    /**
     * True when the file was written atomically.
     * @since 1.14
     */
    ok: boolean;
    /**
     * Why the write failed or was refused.
     * @since 1.14
     */
    error?: string;
}

/** One directory entry returned by `Workspace.ListDirAsync`. */
interface DirEntry {
    /**
     * File or directory name.
     * @since 1.14
     */
    name: string;
    /**
     * Workspace-relative path using `/` separators.
     * @since 1.14
     */
    path: string;
    /**
     * True when the entry is a directory.
     * @since 1.14
     */
    isDir: boolean;
    /**
     * File size in bytes (0 for directories).
     * @since 1.14
     */
    size: number;
    /**
     * Last modified timestamp in milliseconds since Unix epoch.
     * @since 1.14
     */
    modified: number;
}

/** Metadata returned by `Workspace.StatAsync`. On remote/`wasm32` `/api/fs/list` fallback, `size` and `modified` are unavailable and reported as `0`. */
interface StatResult {
    /**
     * True when the path exists inside the active workspace.
     * @since 1.14
     */
    exists: boolean;
    /**
     * True when the path is a directory.
     * @since 1.14
     */
    isDir: boolean;
    /**
     * File size in bytes.
     * @since 1.14
     */
    size: number;
    /**
     * Last modified timestamp in milliseconds since Unix epoch.
     * @since 1.14
     */
    modified: number;
}

/** Options for `Workspace.SearchFilesAsync`. */
interface SearchFilesOptions {
    /**
     * Maximum number of matching paths to return (defaults to 100).
     * @since 1.14
     */
    limit?: number;
}

/** Options for `Workspace.PickFileAsync`. */
interface PickFileOptions {
    /**
     * Native dialog title.
     * @since 1.14
     */
    title?: string;
    /**
     * Allow choosing multiple files.
     * @since 1.14
     */
    multiple?: boolean;
    /**
     * Allowed file extensions without leading dots (e.g. `{ "json", "txt" }`).
     * @since 1.14
     */
    extensions?: string[];
}

/** Options for `Workspace.PickDirectoryAsync`. */
interface PickDirectoryOptions {
    /**
     * Native dialog title.
     * @since 1.14
     */
    title?: string;
}

/** An active filesystem watcher confined to the active workspace. Automatically closed when the owning plugin half reloads or stops. */
interface WatchHandle {
    /**
     * Stops watching the path and releases OS resources.
     * @since 1.14
     */
    Close(): void;
    /**
     * Fires with the workspace-relative path when a change is observed on disk.
     * @since 1.14
     */
    readonly Changed: Signal<[string]>;
}

/** Capabilities declared by a server-managed plugin. */
interface ServerPluginFeatures {
    /**
     * Runs server-side hooks or tools.
     * @since 1.14
     */
    server: boolean;
    /**
     * Contributes TUI surfaces.
     * @since 1.14
     */
    tui: boolean;
    /**
     * Exposes RPC endpoints.
     * @since 1.14
     */
    rpc: boolean;
    /**
     * Contributes desktop/web GUI plugins.
     * @since 1.14
     */
    gui: boolean;
}

/** One server plugin entry returned by `Plugins.ListAsync` or `Plugins.CheckUpdatesAsync`. */
interface ServerPluginInfo {
    /**
     * Plugin identifier.
     * @since 1.14
     */
    id: string;
    /**
     * Display label.
     * @since 1.14
     */
    label: string;
    /**
     * Origin kind (`builtin`, `package`, `local`, `sdk`, or server-provided kind).
     * @since 1.14
     */
    source: string;
    /**
     * Package target specifier to pass to `Plugins.UpdateAsync`, when sourced from a package.
     * @since 1.14
     */
    target?: string;
    /**
     * Installed package version, when sourced from a package.
     * @since 1.14
     */
    version?: string;
    /**
     * True when a newer package version is available.
     * @since 1.14
     */
    outdated: boolean;
    /**
     * True while the server is updating this package.
     * @since 1.14
     */
    updating?: boolean;
    /**
     * Runtime status (`active`, `failed`, or server-provided status).
     * @since 1.14
     */
    state: string;
    /**
     * Failure description when `state` is `failed`.
     * @since 1.14
     */
    error?: string;
    /**
     * Capabilities declared by the plugin.
     * @since 1.14
     */
    features: ServerPluginFeatures;
}

/** Options for `Embeds.CreateAsync`. */
interface EmbedCreateOptions {
    /** Initial URL (`https://`, loopback `http://127.0.0.1` / `http://localhost`, `about:blank`, or `data:text/html`). */
    url?: string;
    /** Inline HTML document rendered inside an isolated private context. */
    html?: string;
    /** Initial title shown before the document sets one. */
    title?: string;
    /** Initial logical viewport width in points. */
    width?: number;
    /** Initial logical viewport height in points. */
    height?: number;
    /**
     * Optional background color (semantic token or hex) painted behind the embed surface before first load.
     * @since 1.15
     */
    backgroundColor?: Color;
    /**
     * Optional initial CSS injected into the embed once its document loads.
     * @since 1.15
     */
    css?: string;
}

/** Current state of an embedded web surface returned by `Embeds.State`. */
interface EmbedState {
    /** Embed lifecycle phase. */
    status: "loading" | "ready" | "error" | "unavailable" | "closed";
    /** Current document URL. */
    url: string;
    /** Current document title. */
    title: string;
    /** Whether a navigation or reload is currently in progress. */
    loading: boolean;
    /** Whether back history navigation is available. */
    canGoBack: boolean;
    /** Whether forward history navigation is available. */
    canGoForward: boolean;
    /** Last policy refusal or page load error, when present. */
    error?: string;
}

/** `ui.embed` props. Renders a plugin-owned isolated web surface inside any panel, dialog, slot or auxiliary window. */
interface UiEmbedProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** Accessible name for the embedded web surface. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /** Opaque embed id returned by `Embeds.CreateAsync`. */
    embed: string;
    /** Corner radius in points. */
    radius?: number;
}

/** Props passed to a contributed window's `render(view, props)` callback. */
interface WindowProps {
    /** Window contribution id. */
    id: string;
    /** Current window title. */
    title: string;
    /** Whether this auxiliary window currently holds OS focus. */
    focused: boolean;
    /** Current logical content width in points. */
    width: number;
    /** Current logical content height in points. */
    height: number;
}

/** A floating or auxiliary Rune window contributed with `ctx.AddWindow`. */
interface WindowSpec {
    /** Window id within the plugin. */
    id: string;
    /** Initial window title and accessible name. */
    title: string;
    /** Initial logical content width in points. */
    width: number;
    /** Initial logical content height in points. */
    height: number;
    /** Minimum logical content width in points. */
    minWidth?: number;
    /** Minimum logical content height in points. */
    minHeight?: number;
    /** Whether the user can resize the window. Defaults to `true`. */
    resizable?: boolean;
    /** Keep the window above normal windows. Defaults to `false`. */
    alwaysOnTop?: boolean;
    /** Borderless window without OS titlebar chrome. Defaults to `false`. */
    frameless?: boolean;
    /** Transparent window background for HUDs and floating islands. Defaults to `false`. */
    transparent?: boolean;
    /**
     * Passes pointer events through the window to windows underneath (passive HUD overlays). Defaults to `false`.
     * @since 1.15
     */
    clickThrough?: boolean;
    /** Draws the auxiliary window's content. */
    render: (view: View, props: WindowProps) => UiNode | null | undefined;
    /** Runs when the auxiliary window closes. */
    onClose?: () => void;
}

/** Optional placement and chrome overrides for `Windows.Open`. */
interface WindowOpenOptions {
    /** Overrides the window title when opening. */
    title?: string;
    /** Outer X position in logical desktop points. */
    x?: number;
    /** Outer Y position in logical desktop points. */
    y?: number;
    /** Initial logical content width in points. */
    width?: number;
    /** Initial logical content height in points. */
    height?: number;
    /** Overrides always-on-top state when opening. */
    alwaysOnTop?: boolean;
    /**
     * Overrides click-through passthrough when opening.
     * @since 1.15
     */
    clickThrough?: boolean;
}

/** Status entry for one contributed window returned by `Windows.List`. */
interface WindowInfo {
    /** Window contribution id. */
    id: string;
    /** Current window title. */
    title: string;
    /** Whether the window is currently open. */
    open: boolean;
    /** Whether the window currently holds OS focus. */
    focused: boolean;
}

/** One ordered user or assistant turn returned by `Timeline.Turns`. */
interface TurnSummary {
    /**
     * Stable turn identifier.
     * @since 1.15
     */
    id: string;
    /**
     * Message id anchoring this turn in the session transcript.
     * @since 1.15
     */
    messageId: string;
    /**
     * Whether this turn is a user prompt or an assistant reply.
     * @since 1.15
     */
    role: TurnRole;
    /**
     * Plain text summary of the turn.
     * @since 1.15
     */
    text: string;
    /**
     * Epoch timestamp in milliseconds, or 0 when unknown.
     * @since 1.15
     */
    timestamp: number;
    /**
     * Number of steps in this turn.
     * @since 1.15
     */
    steps: number;
    /**
     * Whether this turn has finished.
     * @since 1.15
     */
    completed: boolean;
}

/** Options for `Timeline.ScrollToMessage`. */
interface TimelineScrollOptions {
    /**
     * When true, briefly pulse-highlights the target message after scrolling.
     * @since 1.15
     */
    highlight?: boolean;
}

/** Options for `Composer.SetGhostText`. */
interface GhostTextOptions {
    /**
     * Visual style for the ghost text. Defaults to `"suggestion"`.
     * @since 1.15
     */
    kind?: GhostTextKind;
}

/** File line-range attachment passed to `Composer.AttachFile`. */
interface ComposerFileAttachmentSpec {
    /**
     * Workspace-relative or absolute file path.
     * @since 1.15
     */
    path: string;
    /**
     * Optional 1-based starting line number.
     * @since 1.15
     */
    startLine?: number;
    /**
     * Optional 1-based ending line number.
     * @since 1.15
     */
    stopLine?: number;
    /**
     * Optional comment attached to the file reference.
     * @since 1.15
     */
    comment?: string;
    /**
     * Optional short snippet preview shown on the attachment card.
     * @since 1.15
     */
    preview?: string;
    /**
     * Origin label (`"file"` or `"review"`).
     * @since 1.15
     */
    origin?: string;
}

/** Structured note attachment passed to `Composer.AttachNote`. */
interface ComposerNoteAttachmentSpec {
    /**
     * Note comment body sent to the model.
     * @since 1.15
     */
    text: string;
    /**
     * Optional short card title.
     * @since 1.15
     */
    title?: string;
    /**
     * Optional link target revealed when clicking the card.
     * @since 1.15
     */
    href?: string;
    /**
     * Optional origin identifier (defaults to the plugin id).
     * @since 1.15
     */
    origin?: string;
}

/** Fields updated by `Composer.UpdateAttachment`. */
interface ComposerAttachmentPatch {
    /**
     * Replacement comment text.
     * @since 1.15
     */
    comment?: string;
    /**
     * Replacement preview snippet.
     * @since 1.15
     */
    preview?: string;
}

/** An inline draft comment stored on the active session (`Comments.List`). */
interface DraftComment {
    /**
     * Unique draft comment id.
     * @since 1.15
     */
    id: string;
    /**
     * Workspace-relative file path.
     * @since 1.15
     */
    file: string;
    /**
     * 1-based starting line number.
     * @since 1.15
     */
    startLine: number;
    /**
     * 1-based ending line number.
     * @since 1.15
     */
    stopLine: number;
    /**
     * Draft comment body.
     * @since 1.15
     */
    comment: string;
    /**
     * Diff side (`"old"` or `"new"`), when attached to a diff.
     * @since 1.15
     */
    side?: CommentSide;
}

/** Input for `Comments.Add`. */
interface DraftCommentSpec {
    /**
     * Workspace-relative file path.
     * @since 1.15
     */
    file: string;
    /**
     * 1-based starting line number.
     * @since 1.15
     */
    startLine: number;
    /**
     * 1-based ending line number.
     * @since 1.15
     */
    stopLine: number;
    /**
     * Draft comment body.
     * @since 1.15
     */
    comment: string;
    /**
     * Optional diff side (`"old"` or `"new"`).
     * @since 1.15
     */
    side?: CommentSide;
}

/** One file entry passed to `Diff.FromFiles`. */
interface CustomDiffFile {
    /**
     * Display file path.
     * @since 1.15
     */
    path: string;
    /**
     * Original file text before changes.
     * @since 1.15
     */
    before?: string;
    /**
     * Modified file text after changes.
     * @since 1.15
     */
    after?: string;
    /**
     * Optional explicit file status; inferred from `before` and `after` when omitted.
     * @since 1.15
     */
    status?: CustomDiffFileStatus;
}

/** The host-resolved OpenCode CLI command and leading arguments (`App.CliCommand`). */
interface CliCommand {
    /**
     * Executable path or command name.
     * @since 1.15
     */
    program: string;
    /**
     * Leading arguments to pass before subcommands.
     * @since 1.15
     */
    args: string[];
}

/** A server's network endpoint without credentials (`Servers.Endpoint`). */
interface ServerEndpointInfo {
    /**
     * The server's key (`local`, `<plugin>:<id>`, or address).
     * @since 1.15
     */
    key: string;
    /**
     * The server's base URL (never includes credentials).
     * @since 1.15
     */
    url: string;
    /**
     * True when the server runs on this machine and shares its local filesystem.
     * @since 1.15
     */
    sameMachine: boolean;
}

/** A short-lived device pairing code returned by `Server.PairAsync`. */
interface PairingCode {
    /**
     * Single-use pairing code.
     * @since 1.15
     */
    code: string;
    /**
     * Lifetime of the code in seconds.
     * @since 1.15
     */
    expiresIn: number;
}

/** Options for `Workspace.CreateDirAsync`. */
interface CreateDirOptions {
    /**
     * Create missing parent directories inside the workspace.
     * @since 1.15
     */
    recursive?: boolean;
}

/** Options for `Workspace.DeleteFileAsync`. */
interface DeleteFileOptions {
    /**
     * Recursively delete a directory and its contents.
     * @since 1.15
     */
    recursive?: boolean;
}

/** Options for `Workspace.RenameFileAsync`. */
interface RenameFileOptions {
    /**
     * Allow overwriting an existing file at the destination path.
     * @since 1.15
     */
    overwrite?: boolean;
}

/** Payload of `Workspace.Removed` when a workspace or project is removed. */
interface WorkspaceRemoved {
    /**
     * The server key that owned the workspace.
     * @since 1.15
     */
    server: string;
    /**
     * The removed workspace directory path.
     * @since 1.15
     */
    directory: string;
}

/** Options for `Images.Load` and `Images.LoadWorkspace`. */
interface ImageLoadOptions {
    /**
     * Optional maximum width or height in pixels; larger raster images are downscaled off the UI thread.
     * @since 1.15
     */
    maxSize?: number;
}

/** Cache hit/miss counts over the window's active observation span. */
interface PerfCacheCounts {
    /** Total cache hits. */
    hits: number;
    /** Total cache misses. */
    misses: number;
    /** Ratio hits / (hits + misses) in [0, 1]. Omitted when hits + misses is 0. */
    hitRate?: number;
}

/** Real cache hit/miss counters from Rune (`memo`, `paint`) and host app cache slot 0 (`app`). */
interface PerfCaches {
    /** Rolling Rune view-memo cache counts across the 1,000-frame stats window. */
    memo: PerfCacheCounts;
    /** Rolling Rune paint-keep cache counts across the 1,000-frame stats window. */
    paint: PerfCacheCounts;
    /** Accumulated host app plugin-surface memo cache counts (slot 0). */
    app: PerfCacheCounts;
}

/** Window capture commands. */
type PerfAction = "capture" | "clear";

/** Armed freezes after retaining the first measured drawn frame at or above the work budget. */
type PerfCapture = "live" | "armed" | "frozen";

/** Synchronous validation and queue admission. A no-op is still a valid command. */
type PerfControlResult = "queued" | "invalidAction" | "invalidArgument" | "noWindow" | "denied";

/** Half-open measured-work bin in milliseconds. No enclosing bin object means no samples. */
interface PerfBin {
    /** Inclusive lower bound. */
    lowerMs: number;
    /** Exclusive upper bound. Omitted only for the open-ended overflow bin. */
    upperExclusiveMs?: number;
}

/** Upstream rolling measured-work window. Count, exact threshold verdict, means, max and quantile bins refer to the same window. */
interface PerfLatency {
    /** Number of measured drawn frames retained (0–1,000). */
    count: number;
    /** Readiness target for this configuration. */
    minimumSamples: number;
    /** Inclusive breach threshold in milliseconds. */
    budgetMs: number;
    /** Exact number at or above budget. */
    breaches: number;
    /** Exact P99.5 verdict, independent of bin rounding. */
    verdict: "warming" | "calm" | "breach";
    /** Nearest-rank quantile bin; omitted for an empty window. */
    p50?: PerfBin;
    /** Nearest-rank quantile bin; omitted for an empty window. */
    p95?: PerfBin;
    /** Nearest-rank quantile bin; omitted for an empty window. */
    p99?: PerfBin;
    /** Nearest-rank quantile bin; omitted for an empty window. */
    p995?: PerfBin;
    /** Measured-work mean, if any. */
    meanMs?: number;
    /** Exact maximum measured work, if any. */
    maxMs?: number;
}

/** Classification from the upstream activity tracker. */
interface PerfActivity {
    /** Rest means a real lifecycle rest notification; phantomWake is a symptom. */
    kind: "unknown" | "rest" | "idle" | "active" | "phantomWake";
    /** Present only for active. */
    drawnHz?: number;
    /** Present only for phantomWake. */
    unchangedHz?: number;
}

/** Exclusive CPU wall times as measured; never normalized to encoded work. */
interface PerfStages {
    /** Sparse map of stable lower-camel stage names to milliseconds. Other includes unknown future stages. Missing known keys within available attribution have zero time. */
    exclusiveMs: Record<string, number>;
    /** Upstream StageTimes.group, by stable name: host, view, layout, text, paint, encodeSubmit, pacing, other. */
    groupMs: Record<string, number>;
    /** Upstream largest eligible non-root, non-pacing stage; omitted if none. */
    largestWorkStage?: string;
}

/** A drawn frame in the plot ring. Optional fields distinguish unavailable input or attribution from a measured zero. */
interface PerfPoint {
    /** Unsigned window-local frame sequence in decimal; opaque identity, no JS precision loss. */
    seq: string;
    /** Monotonic milliseconds from a common launch origin. */
    atMs: number;
    /** Measured update plus encode; never a display interval. */
    workMs?: number;
    /** Per-window input to encoding, not input to presentation. */
    inputToFrameMs?: number;
    /** Bytes requested on the UI thread during this attributed redraw. */
    uiAllocBytes?: number;
    /** Allocation requests for the same interval. */
    uiAllocRequests?: number;
    /** Upstream rolling P99.5 when this sample was recorded. */
    rollingP995?: PerfBin;
    /** Default upstream exclusive stage groups in milliseconds. Omitted if attribution is unavailable. Plot points do not carry the full per-stage breakdown. */
    groupMs?: Record<string, number>;
}

/** A selected frame with individual upstream stage attribution. */
interface PerfFrameDetail {
    /** Unsigned window-local frame sequence in decimal; opaque identity, no JS precision loss. */
    seq: string;
    /** Monotonic milliseconds from a common launch origin. */
    atMs: number;
    /** Measured update plus encode; never a display interval. */
    workMs?: number;
    /** Per-window input to encoding, not input to presentation. */
    inputToFrameMs?: number;
    /** Bytes requested on the UI thread during this attributed redraw. */
    uiAllocBytes?: number;
    /** Allocation requests for the same interval. */
    uiAllocRequests?: number;
    /** Upstream rolling P99.5 when this sample was recorded. */
    rollingP995?: PerfBin;
    /** Default upstream exclusive stage groups in milliseconds. Omitted if attribution is unavailable. Plot points do not carry the full per-stage breakdown. */
    groupMs?: Record<string, number>;
    /** Raw exclusive durations for this selected frame, if attribution was valid. */
    stages?: PerfStages;
}

/** A published view of one WindowMonitor. */
interface PerfWindow {
    /** Window data publication revision (unchanged on an image decode alone). */
    revision: number;
    /** True when demand is visible and capture is live or armed. */
    observed: boolean;
    /** Selected capture mode, independently of demand. */
    capture: PerfCapture;
    /** Observed activity. */
    activity: PerfActivity;
    /** Rolling work statistics. */
    latency: PerfLatency;
    /** Plot, oldest first; at most 180. */
    frames: PerfPoint[];
    /** Recent threshold crossings, oldest first; at most 16. */
    recentBreaches: PerfFrameDetail[];
    /** Worst measured frame in the plot ring, not the 1,000-frame max. */
    worst?: PerfFrameDetail;
    /** Upstream held peak, when present. */
    heldPeak?: PerfFrameDetail;
    /** Mean over complete attributions in the rolling measured window. */
    meanStages?: PerfStages;
    /** Denominator of meanStages. */
    eligibleStageFrames: number;
    /** Upstream highest cumulative eligible stage on breaching frames, not necessarily the largest mean stage. */
    dominantBreachStage?: string;
    /** Real rolling Rune memo/paint cache counts and accumulated app surface memo counts. */
    caches: PerfCaches;
}

/** A process reading stamped at acquisition. Missing counters are omitted; zero is a measured value. */
interface PerfMemoryPoint {
    /** Same launch monotonic origin as frame atMs. */
    atMs: number;
    /** Current resident set. */
    residentBytes?: number;
    /** Peak resident set. */
    residentPeakBytes?: number;
    /** Private committed bytes, where reported. */
    privateCommitBytes?: number;
    /** Anonymous resident bytes, where reported. */
    anonymousResidentBytes?: number;
    /** macOS physical footprint. */
    footprintBytes?: number;
    /** macOS peak physical footprint. */
    footprintPeakBytes?: number;
    /** Counted allocator's signed live bytes, if installed. */
    heapLiveBytes?: number;
    /**
     * Live mimalloc arena committed bytes (Windows native only; omitted on Unix release, web, and seeded scenes).
     * @since 1.19
     */
    allocatorCommittedBytes?: number;
    /**
     * Live mimalloc arena reserved bytes (native mimalloc builds only; omitted on web and seeded scenes).
     * @since 1.19
     */
    allocatorReservedBytes?: number;
}

/** Process-wide measurements as published for this window. A frozen window retains its process selection; other windows continue. */
interface PerfProcess {
    /** Revision of the selected process data; independent of window.revision. */
    revision: number;
    /** Waiting for the first native sample, sample acquired, or no platform sampler. */
    status: "waiting" | "available" | "unsupported";
    /** Oldest first; at most 24. Empty when waiting or unsupported. */
    samples: PerfMemoryPoint[];
    /** Signed upstream OLS slope. Omitted without sufficient data. */
    rssBytesPerSecond?: number;
    /** Signed before minus after, only for a paired rest measurement. */
    lastRestRssDropBytes?: number;
    /** Monotonic milliseconds (same launch origin as samples[].atMs) of the paired rest reclaim event. Omitted when none. */
    lastRestReclaimAtMs?: number;
}

/** Separate window and process views. Rendering, chart colors, and UI controls are not measurements. */
interface PerfSnapshot {
    /** Current window only. */
    window: PerfWindow;
    /** Current process only; never sum across windows. */
    process: PerfProcess;
}

/** Grouped exclusive CPU wall times in milliseconds (omitting per-stage `exclusiveMs` maps for compact steady-state polling). */
interface PerfStageGroups {
    /**
     * Upstream StageTimes.group, by stable name: host, view, layout, text, paint, encodeSubmit, pacing, other.
     * @since 1.19
     */
    groupMs: Record<string, number>;
    /**
     * Upstream largest eligible non-root, non-pacing stage; omitted if none.
     * @since 1.19
     */
    largestWorkStage?: string;
}

/** Compact summary of a selected peak frame without per-stage `exclusiveMs` maps. */
interface PerfFrameSummary {
    /**
     * Unsigned window-local frame sequence in decimal; opaque identity, no JS precision loss.
     * @since 1.19
     */
    seq: string;
    /**
     * Measured update plus encode in milliseconds.
     * @since 1.19
     */
    workMs?: number;
    /**
     * Grouped exclusive stage durations for this frame, if attribution was valid.
     * @since 1.19
     */
    stages?: PerfStageGroups;
}

/** Compact scalar summary of a published `WindowMonitor` snapshot, omitting `frames[]`, `recentBreaches[]`, and per-stage `exclusiveMs` maps. Pair with `ui.perfChart` for native GPU vector plots. */
interface PerfWindowSummary {
    /**
     * Window data publication revision.
     * @since 1.19
     */
    revision: number;
    /**
     * True when demand is visible and capture is live or armed.
     * @since 1.19
     */
    observed: boolean;
    /**
     * Selected capture mode, independently of demand.
     * @since 1.19
     */
    capture: PerfCapture;
    /**
     * Observed activity.
     * @since 1.19
     */
    activity: PerfActivity;
    /**
     * Rolling work statistics.
     * @since 1.19
     */
    latency: PerfLatency;
    /**
     * Auto-expanded Y-axis ceiling in milliseconds matching `ui.perfChart` (8, 16, 24, 32, 48, or 64 ms).
     * @since 1.19
     */
    ceilMs: number;
    /**
     * True when at least one measured or ring-buffered frame exists.
     * @since 1.19
     */
    hasFrames: boolean;
    /**
     * Arithmetic mean of `uiAllocBytes` across attributed frames in the plot ring; omitted when none.
     * @since 1.19
     */
    meanAllocBytes?: number;
    /**
     * Most recent finite `inputToFrameMs` in the plot ring; omitted when none.
     * @since 1.19
     */
    latestInputMs?: number;
    /**
     * Worst measured frame in the plot ring, not the 1,000-frame max.
     * @since 1.19
     */
    worst?: PerfFrameSummary;
    /**
     * Upstream held peak, when present.
     * @since 1.19
     */
    heldPeak?: PerfFrameSummary;
    /**
     * Mean grouped stage durations over complete attributions in the rolling measured window.
     * @since 1.19
     */
    meanStages?: PerfStageGroups;
    /**
     * Denominator of `meanStages`.
     * @since 1.19
     */
    eligibleStageFrames: number;
    /**
     * Upstream highest cumulative eligible stage on breaching frames.
     * @since 1.19
     */
    dominantBreachStage?: string;
    /**
     * Real rolling Rune memo/paint cache counts and accumulated app surface memo counts.
     * @since 1.19
     */
    caches: PerfCaches;
}

/** Compact process-wide memory summary omitting the `samples[]` history array. */
interface PerfProcessSummary {
    /**
     * Revision of the selected process data; independent of `window.revision`.
     * @since 1.19
     */
    revision: number;
    /**
     * Waiting for the first native sample, sample acquired, or no platform sampler.
     * @since 1.19
     */
    status: "waiting" | "available" | "unsupported";
    /**
     * Most recent acquired process memory sample; omitted when waiting or unsupported.
     * @since 1.19
     */
    latest?: PerfMemoryPoint;
    /**
     * Signed upstream OLS slope. Omitted without sufficient data.
     * @since 1.19
     */
    rssBytesPerSecond?: number;
    /**
     * Signed before minus after, only for a paired rest measurement.
     * @since 1.19
     */
    lastRestRssDropBytes?: number;
    /**
     * Monotonic milliseconds of the paired rest reclaim event. Omitted when none.
     * @since 1.19
     */
    lastRestReclaimAtMs?: number;
}

/** Compact scalar summary returned by `Diagnostics.PerfSummary()` without history arrays. */
interface PerfSummary {
    /**
     * Current window only.
     * @since 1.19
     */
    window: PerfWindowSummary;
    /**
     * Current process only; never sum across windows.
     * @since 1.19
     */
    process: PerfProcessSummary;
}

/** `ui.perfChart` props. Renders a native GPU vector chart directly from the current window's published `PerfSnapshot`. */
interface UiPerfChartProps {
    /** Identity among siblings across renders, and the anchor key for popovers and menus. */
    key?: string;
    /** Width. */
    w?: UiSize;
    /** Height. */
    h?: UiSize;
    /** Minimum width. */
    minW?: number;
    /** Minimum height. */
    minH?: number;
    /** Maximum width. */
    maxW?: number;
    /** Maximum height. */
    maxH?: number;
    /** Share of a stack's free space. */
    grow?: number;
    /** May shrink below its content size. */
    shrink?: boolean;
    /** Padding on every side. */
    pad?: number;
    /** Left and right padding. */
    px?: number;
    /** Top and bottom padding. */
    py?: number;
    /** Top padding. */
    pt?: number;
    /** Right padding. */
    pr?: number;
    /** Bottom padding. */
    pb?: number;
    /** Left padding. */
    pl?: number;
    /** Margin on every side. */
    m?: number;
    /** Left and right margin. */
    mx?: number;
    /** Top and bottom margin. */
    my?: number;
    /** Top margin. */
    mt?: number;
    /** Right margin. */
    mr?: number;
    /** Bottom margin. */
    mb?: number;
    /** Left margin. */
    ml?: number;
    /** Takes the node out of flow, at these offsets from its parent's edges. */
    pin?: UiPin;
    /** 0 to 1. */
    opacity?: number;
    /** The accessibility role. */
    role?: Role;
    /** The accessible name. */
    label?: string;
    /** A tooltip. */
    help?: string;
    /** Where the tooltip shows. Defaults to below. */
    helpSide?: Side;
    /**
     * Keeps the tooltip showing while true, whatever the pointer does, as Desktop's `Tooltip forceOpen`: a Copy button's "Copied" for a moment after the press.
     * @since 1.7
     */
    helpOpen?: boolean;
    /** Which way the subtree reads, as HTML's `dir` does: `ltr` or `rtl` keeps a figure or a path in that order inside a window running the other way, `auto` takes a text's first strong direction (a name). On `ui.field` it is the value's direction, as on an `input`: `auto` starts an Arabic name at the right, `ltr` keeps an address or a host left to right. Defaults to the window's. */
    dir?: "ltr" | "rtl" | "auto";
    /**
     * The pointer's shape over the node and over what is inside it that sets none, by its CSS `cursor` name. Desktop shows the arrow on controls; set this only where its style sheet names another cursor, as the browser's address field does (`text`).
     * @since 1.10
     */
    cursor?: "default" | "pointer" | "text" | "grab" | "grabbing" | "not-allowed" | "move" | "col-resize" | "row-resize" | "ew-resize" | "ns-resize" | "nwse-resize" | "nesw-resize" | "crosshair" | "cell" | "zoom-in" | "zoom-out";
    /**
     * Which chart geometry to paint.
     * @since 1.19
     */
    kind: PerfChartKind;
    /**
     * Stage ring attribution source (`"avg"` rolling mean or `"spike"` worst peak). Defaults to `"avg"`; ignored for other kinds.
     * @since 1.19
     */
    stageMode?: "avg" | "spike";
    /**
     * Optional Y-axis ceiling in milliseconds for frame charts; defaults to the host's auto-expanded ceiling matching `PerfWindowSummary.ceilMs`.
     * @since 1.19
     */
    ceilMs?: number;
    /**
     * Optional donut stroke width in points for `stageRing`. Defaults to 6.5.
     * @since 1.19
     */
    strokeWidth?: number;
    /**
     * Optional verified breach culprit stage-group key highlighted in vermilion on `stageRing`.
     * @since 1.19
     */
    culpritKey?: string;
}

// Services ----------------------------------------------------------------------------------------

/** The sessions the app holds. Both halves: `ctx.GetService("Sessions")`. */
interface SessionsService {
    /** A session by id. Since 1.14, pass `server` (`ServerInfo.key`, `local` for the app's own server) to read from another connected server. */
    Get(sessionId: string, server?: string): Session | null;
    /**
     * Known sessions, optionally filtered by server (`*` for all connected servers) and directory.
     * @since 1.14
     */
    List(options?: SessionListOptions): Session[];
    /** The session this window shows. Always `null | undefined` in the app half. */
    Routed(): Session | null;
    /** The sessions of open tabs. */
    Open(): Session[];
    /**
     * Marks a session as owned by this plugin. `hideFromList` hides the row from sidebar and tab lists, `badge` appends a label to the row title, and `icon` is stored for future sidebar icon support. Pass `null` to clear.
     * @since 1.22
     */
    SetOwner(sessionId: string, spec?: SessionOwnerSpec): void;
    /** Fires with a session after it changes. */
    readonly Changed: Signal<[Session]>;
    /** Fires as this window routes another session, or none. */
    readonly RoutedChanged: Signal<[Session | undefined]>;
}

/** The server's model catalog. Both halves: `ctx.GetService("Models")`. */
interface ModelsService {
    /** How the catalog names a model. */
    Get(providerId: string, modelId: string): ModelInfo;
    /**
     * Every model currently in the host's catalog.
     * @since 1.5
     */
    List(): ModelEntry[];
    /**
     * Replaces this plugin's inline model-picker badges. Pass an empty list to clear them. Window halves only.
     * @since 1.5
     */
    SetBadges(badges: ModelBadge[]): void;
    /**
     * Replaces this plugin's OpenCode Go usage meter in the model picker header. Pass `null | undefined` to clear it. Window halves only.
     * @since 1.15
     */
    SetGoUsage(go?: GoUsage): void;
    /** Fires when the catalog changes. */
    readonly Changed: Signal<[]>;
}

/** The OpenCode server this window works with: the server of the session or draft it shows, so a panel in a tab from another server talks to that server. A path that starts with `local:` goes to the app's own server. In the app half, the app's own server. Both halves: `ctx.GetService("Server")`. */
interface ServerService {
    /** Sends a request with a JSON body, off the UI thread. Pass `options.server` to target any connected server. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    RequestAsync<T = any>(method: HttpMethod, path: string, body?: any, options?: ServerRequestOptions): Promise<ServerResponse<T>>;
    /** A GET of `path`, cached until `version` changes. Safe in a render: it is synchronous, and the window redraws when the answer lands. With `items`, a list's answer comes split into `items` off the UI thread instead of decoded into `json`. Since 1.14, pass `options` (or an options object as the 3rd argument) with `server` to target any connected server. */
    Resource<T = any>(path: string, version: MemoVersion, items?: boolean, options?: ServerResourceOptions): Resource<T>;
    Resource<T = any>(path: string, version: MemoVersion, options?: ServerResourceOptions): Resource<T>;
    /** Drops this plugin's cached reads whose path starts with `prefix`. */
    Invalidate(prefix: string): void;
    /** A signal for server events whose type starts with `prefix`. Fires for the window's active server by default; since 1.14, pass `options.server` for a specific connected server or `*` for all connected servers. */
    OnEvent<T = any>(prefix: string, options?: ServerEventOptions): Signal<[ServerEvent<T>]>;
    /** Percent-encodes text for a path or query. */
    EncodeUri(text: string): string;
    /** The version it reported. */
    Version(): string | null;
    /** It runs on this machine. */
    IsLocal(): boolean;
    /**
     * The window works with a live server rather than an offline fixture.
     * @since 1.5
     */
    IsLive(): boolean;
    /** The app may change things on it. */
    CanWrite(): boolean;
    /**
     * Requests a short-lived device pairing code from the server (`POST /api/pair`). Returns `null | undefined` on failure. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability server-write
     * @since 1.15
     */
    PairAsync(options?: ServerRequestOptions): Promise<PairingCode | null>;
    /**
     * Calls a server plugin RPC method (`POST /api/rpc/<rpcId>/<method>`). Also satisfied by `server-write`. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability server-rpc
     * @since 1.15
     */
    RpcAsync<T = any, TInput = any>(rpcId: string, method: string, input?: TInput, options?: ServerRequestOptions): Promise<ServerResponse<T>>;
    /** Fires as its event connection goes up or down. */
    readonly Connected: Signal<[boolean]>;
}

/** The servers the app lists. Both halves: `ctx.GetService("Servers")`. */
interface ServersService {
    /** Every listed server. */
    List(): ServerInfo[];
    /** The key of the server this window works with now. */
    Current(): string | null;
    /** A server's latest health check. */
    Health(key: string): ServerHealth | null;
    /**
     * Shows a listed server on Home. Every listed server stays connected, so nothing switches and no tab closes.
     * @capability servers
     */
    Connect(key: string): void;
    /**
     * Returns a server's base URL and `sameMachine` flag (defaults to the window's active server, or `local` in the app half). Never exposes credentials.
     * @since 1.15
     */
    Endpoint(key?: string): ServerEndpointInfo | null;
    /** Fires when the list or a server's state changes. */
    readonly Changed: Signal<[]>;
}

/**
 * HTTP requests off the UI thread. Both halves: `ctx.GetService("Http")`.
 * @capability network
 */
interface HttpService {
    /** Sends a request. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    FetchAsync<T = any>(request: HttpRequest): Promise<HttpResponse<T>>;
}

/**
 * Child processes the host supervises. Both halves: `ctx.GetService("Process")`.
 * @capability process
 * @platform desktop
 */
interface ProcessService {
    /** Starts a process. A program that cannot start still returns a handle, whose `Exited` fires with the error. */
    Spawn(spec: ProcessSpec): ProcessHandle;
    /** Starts a process and resolves when it exits, with all its output. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    RunAsync(spec: ProcessSpec): Promise<ProcessOutput>;
}

/** Values the host saves for this plugin in the app's database. Both halves and every window share one copy. Every value is in memory before the plugin's setup runs, so a read never waits and has the saved value. A `Set` changes the value at once; it reaches the disk within 250 ms, and always when a window hides or closes and when the app quits. Names starting `rune.` are the host's own. Both halves: `ctx.GetService("Store")`. */
interface StoreService {
    /** A global value. */
    Value<T>(name: string, defaultValue: T): StoreValue<T>;
    /** A value per session, kept apart for each server. */
    SessionValue<T>(name: string, defaultValue: T): SessionStoreValue<T>;
    /**
     * An ephemeral in-memory value that survives plugin hot reloads, is never written to SQLite, and resets on app restart.
     * @since 1.14
     */
    Memory<T>(name: string, initial: T): StoreValue<T>;
}

/** Typed values plugins share. A plugin may provide only ids under its own id. Both halves: `ctx.GetService("Contracts")`. */
interface ContractsService {
    /** Provides `value` under `id` (`<plugin>` or `<plugin>.<name>`). From the app half, for the whole process; from a window half, for that window. */
    Provide<T = any>(id: string, value: T): Contribution;
    /** Follows a contract another plugin provides. Keep working while it is not active. */
    Use(id: "browser"): Live<BrowserContract>;
    Use<T = any>(id: string): Live<T>;
    /** Every contract id this half sees, with its state. */
    Summary(): Record<string, LiveState>;
    /**
     * Appends a copy-isolated data snapshot into open N-to-1 registry `registryId` (callers receive fresh clones, not JS-frozen objects). Window-half entries are scoped to the calling window; app-half entries are visible to all windows. Capped at 256 active registries, 1,024 total entries, and 128 entries per plugin. Automatically withdrawn on `Withdraw()`, hot-reload, or VM reap.
     * @since 1.22
     */
    Register<T = any>(registryId: string, item: T): Contribution;
    /**
     * Returns all active items in registry `registryId` in registration order, recording a reactive dependency during surface renders.
     * @since 1.22
     */
    List<T = any>(registryId: string): T[];
    /**
     * Signal fired with `registryId` whenever an entry is added to or withdrawn from that registry.
     * @since 1.22
     */
    RegistryChanged(registryId: string): Signal<[string]>;
}

/** The plugin console. `console.log`, `console.info`, `console.debug`, `console.warn`, and `console.error` write here too. Both halves: `ctx.GetService("Console")`. */
interface ConsoleService {
    /** Writes an information line. */
    Log(...args: any[]): void;
    /** Writes a warning. */
    Warn(...args: any[]): void;
    /** Writes an error, without raising one. */
    Error(...args: any[]): void;
    /** Every plugin's lines, oldest first; a repeat of the last line counts up. Read in a render, it redraws as lines come. */
    Lines(): ConsoleLine[];
    /** Drops every line. */
    Clear(): void;
    /**
     * Runs JavaScript `source` in the window half of plugin `pluginId`, as the plugin console's command bar does: an expression's value, or a statement's completion value, as text. Local and beta builds only; elsewhere it fails.
     * @channel local, beta
     */
    Eval(pluginId: string, source: string): ConsoleEvalResult;
}

/** Short messages in a corner of the window. From the app half, in the focused window. Both halves: `ctx.GetService("Toast")`. */
interface ToastService {
    /** Shows a toast. */
    Show(spec: ToastSpec): ToastHandle;
    /** Shows a `default` toast. */
    Info(title: string, description?: string): ToastHandle;
    /** Shows a `success` toast. */
    Success(title: string, description?: string): ToastHandle;
    /** Shows an `error` toast that stays until dismissed. */
    Error(title: string, description?: string): ToastHandle;
}

/** This plugin's popovers. The host places them, moves focus and closes them. The window half only: `ctx.GetService("Popover")`. */
interface PopoverService {
    /** Opens a popover beside an element, closing any other of this plugin's. */
    Open<TData = Record<string, any>>(spec: PopoverOpenSpec<TData>): void;
    /** Opens it, or closes it when it is open. */
    Toggle<TData = Record<string, any>>(spec: PopoverOpenSpec<TData>): void;
    /** Closes this plugin's open popover. */
    Close(): void;
    /** Whether a popover is open. */
    IsOpen(id: string): boolean;
}

/** This plugin's modal dialogs and host prompt helpers. The window half only: `ctx.GetService("Dialog")`. */
interface DialogService {
    /** Opens a dialog, closing any other of this plugin's. */
    Open<TData = Record<string, any>>(id: string, data?: TData): void;
    /** Closes this plugin's open dialog. */
    Close(): void;
    /** Whether a dialog is open. */
    IsOpen(id: string): boolean;
    /**
     * Whether any modal dialog (host or plugin) is currently open.
     * @since 1.15
     */
    AnyOpen(): boolean;
    /**
     * Opens a confirmation dialog and resolves with true when confirmed or false when cancelled/dismissed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    ConfirmAsync(opts: DialogConfirmSpec): Promise<boolean>;
    /**
     * Opens an alert dialog and resolves when dismissed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    AlertAsync(opts: DialogAlertSpec): Promise<void>;
    /**
     * Opens a text prompt dialog and resolves with the entered text when submitted or `null | undefined` when cancelled. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    PromptAsync(opts: DialogPromptSpec): Promise<string | null>;
    /**
     * Opens a selection dialog and resolves with the chosen option's value or `null | undefined` when cancelled. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    SelectAsync(opts: DialogSelectSpec): Promise<string | null>;
}

/** This window's open session and draft tabs across all connected servers. The window half only: `ctx.GetService("Tabs")`. */
interface TabsService {
    /**
     * All open tabs in strip order.
     * @since 1.14
     */
    List(): TabInfo[];
    /**
     * Opens or focuses a session or draft tab on any connected server, returning its tab id or `null | undefined`.
     * @since 1.14
     */
    Open(spec?: TabOpenSpec): string | null;
    /**
     * Focuses the tab with `tabId`.
     * @since 1.14
     */
    Focus(tabId: string): void;
    /**
     * Closes the tab with `tabId`.
     * @since 1.14
     */
    Close(tabId: string): void;
    /**
     * Moves the tab with `tabId` to position `index`, from 1.
     * @since 1.14
     */
    Move(tabId: string, index: number): void;
    /**
     * Fires when the tab list, order, titles, or active tab changes.
     * @since 1.14
     */
    readonly Changed: Signal<[]>;
}

/** The app's own menus. The window half only: `ctx.GetService("Menu")`. */
interface MenuService {
    /** Opens a menu beside an element or at window coordinates (with optional nested submenus) and resolves when it closes with the picked item's id, or `null | undefined`. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    OpenAsync(spec: MenuOpenSpec): Promise<string | null>;
}

/** Panels, settings and drafts in this window. The window half only: `ctx.GetService("Layout")`. */
interface LayoutService {
    /** Opens or selects one of this plugin's panels, or another plugin's via `<pluginId>:<panelId>`. */
    OpenPanel(panelId: string, options?: OpenPanelOptions): void;
    /** Opens a panel, or closes it when it shows. Accepts own `panelId` or `<pluginId>:<panelId>`. */
    TogglePanel(panelId: string, options?: OpenPanelOptions): void;
    /** Closes a panel's tab. Accepts own `panelId` or `<pluginId>:<panelId>`. */
    ClosePanel(panelId: string, options?: OpenPanelOptions): void;
    /**
     * Hides the side or bottom panel region showing `panelId` without closing its tab.
     * @since 1.15
     */
    HidePanel(panelId: string, options?: OpenPanelOptions): void;
    /** Where a panel is in a session. Defaults to the routed session. Accepts own `panelId` or `<pluginId>:<panelId>`. */
    PanelState(panelId: string, sessionId?: string): PanelState;
    /**
     * The side panel region's current width in logical points.
     * @since 1.15
     */
    SideWidth(): number;
    /**
     * Resizes the side panel region to `width` in logical points (clamped to valid panel width bounds).
     * @since 1.15
     */
    ResizeSide(width: number): void;
    /**
     * Toggles a transient compact (tape) size override for one of the caller plugin's own panels in the routed session without modifying saved panel dimensions or shrinking sibling tabs. Cross-plugin panel keys are ignored.
     * @since 1.16
     */
    SetPanelCompact(panelId: string, compact: boolean): void;
    /**
     * Lists stored panel tab keys (`<plugin>:<tab>`) for the session. Defaults to the routed session.
     * @since 1.15
     */
    StoredPanels(sessionId?: string): string[];
    /**
     * Returns the in-memory per-window scroll offset stored under `key` (not persisted across app restarts), or `null | undefined` if unset.
     * @since 1.15
     */
    ScrollGet(key: string): number | null;
    /**
     * Stores an in-memory per-window scroll offset `offset` (>= 0) under `key` (not persisted across app restarts).
     * @since 1.15
     */
    ScrollSet(key: string, offset: number): void;
    /** Opens Settings at one of this plugin's pages, or at the top. */
    OpenSettings(pageId?: string): void;
    /** Opens a new session's draft in a folder, with a prompt typed in. */
    NewDraft(directory: string, prompt?: string): void;
    /** Opens a new session's draft in a folder on a listed server, with a prompt typed in. Does nothing while the server is not listed. */
    OpenDraft(spec: DraftSpec): void;
    /** Asks for a folder on a server and opens a draft there, as Add project does: the system's folder picker for this machine's server, the server's own folder browser for another. A server that is not listed yet (one the plugin just started) gets 30 seconds to be listed; a newer request replaces a waiting one. */
    OpenProject(serverKey: string, title?: string): void;
    /** The window is narrow-screen sized. */
    Narrow(): boolean;
    /** The file sidebar `ui.panelSidebar` draws. */
    PanelSidebar(): PanelSidebarInfo;
    /** Shows or hides it. */
    TogglePanelSidebar(): void;
    /**
     * Puts it on an edge of the panel, for every side panel.
     * @since 1.9
     */
    MovePanelSidebar(side: PanelSidebarSide): void;
    /** From a `drawer` kind panel's view in a narrow window's More drawer: shows a nested view in the drawer in its place (Desktop's `useDrawer().open`), with a back button named after the panel's view. The panel's render draws it, with `props.drawer` set to `data`. Does nothing elsewhere. */
    OpenDrawerView(title: string, data?: Record<string, any>): void;
    /** A session's side region is open. Defaults to the routed session. */
    RegionOpen(sessionId?: string): boolean;
    /** The side region has the keyboard: the last focus, click or key was in it, as Desktop's side focus reads (`#review-panel[data-focused]`). Read it when a command runs: Desktop's Open browser shortcut focuses the new tab's address only from inside the region. */
    RegionFocused(): boolean;
    /**
     * Moves the keyboard to the element with `key`, or to its first focusable control, and draws its focus ring: where a shortcut leaves the keyboard. Official's Toggle browser toolbar shortcut leaves it on the Options button.
     * @since 1.7
     */
    Focus(key: string): void;
}

/** Routes local links to the plugins that handle them. The window half only: `ctx.GetService("Links")`. */
interface LinksService {
    /** Opens a link with the best handler. False when no handler matches. */
    Open(link: Link): boolean;
    /** Whether a handler matches and says the target exists. */
    Exists(link: Link): boolean;
}

/** Published commands, as the palette runs them. The window half only: `ctx.GetService("Commands")`. */
interface CommandsService {
    /** Runs a command by id: `<plugin>.<id>` or one of the app's. False when it is unknown or disabled. Unprivileged (`User`/`Package`) plugins may pass `input` only to their own commands; host calls disallow `input` and allow non-destructive UI/navigation commands without extra capabilities, while `session.undo`, `session.redo`, `session.compact`, and `prompt.stop` require `server-write`. */
    Run(commandId: string, input?: string): boolean;
    /** A command's effective keybind. */
    Keybind(commandId: string): string | null;
}

/** The theme and the user's appearance settings. Both halves: `ctx.GetService("Theme")`. */
interface ThemeService {
    /** The theme in use. */
    Current(): ThemeInfo;
    /** The dark scheme is in use. */
    IsDark(): boolean;
    /** A color as `#RRGGBBAA` for the current theme. */
    Resolve(color: Color): string;
    /** The user's font family name. */
    Font(family: FontFamily): string;
    /**
     * The configured color scheme preference (`"light"`, `"dark"`, or `"system"`).
     * @since 1.22
     */
    Scheme(): ThemeScheme;
    /**
     * Updates and persists the app's color scheme preference across windows.
     * @since 1.22
     */
    SetScheme(scheme: ThemeScheme): void;
    /** Fires when the theme or scheme changes. */
    readonly Changed: Signal<[ThemeInfo]>;
}

/** The running app. Both halves: `ctx.GetService("App")`. */
interface AppService {
    /** The app's version. */
    readonly Version: string;
    /** Its release channel. */
    readonly Channel: Channel;
    /** The operating system. */
    readonly Platform: Platform;
    /** The commit this build was made from, when the build knows it. */
    readonly Commit?: string;
    /** The changes a local or beta build carries (Desktop's `OPENCODE_BETA_NOTES`): `{ sha, commits, notes }`, each note `{ type, summary, sha, pr?, author? }`, newest first; `null | undefined` in other builds. */
    readonly BetaNotes?: any;
    /** The interface language, such as `"en"`. */
    Locale(): string;
    /** The value of command-line option `--name`. */
    Arg(name: string): string | null;
    /** The folder the app writes its logs to. */
    LogsDir(): string | null;
    /** The folder the app saves downloads to. */
    DownloadsDir(): string | null;
    /**
     * True when reduced motion is enabled by system preference, app setting, or `--reduced-motion`.
     * @since 1.14
     */
    ReducedMotion(): boolean;
    /**
     * Announces status text to assistive technology / screen readers (`"polite"` by default).
     * @since 1.15
     */
    Announce(message: string, politeness?: AnnouncePoliteness): void;
    /** Fires with the new interface language. */
    readonly LocaleChanged: Signal<[string]>;
    /**
     * Fires when the effective reduced-motion preference changes.
     * @since 1.14
     */
    readonly ReducedMotionChanged: Signal<[boolean]>;
    /**
     * Returns the OpenCode CLI command and prefix arguments resolved by the host, or `null | undefined` when unavailable.
     * @since 1.15
     */
    CliCommand(): CliCommand | null;
    /**
     * Number of currently open main host windows.
     * @since 1.15
     */
    HostWindowCount(): number;
    /**
     * This plugin's user-configured options object from `opencode.json`, or an empty object when unset.
     * @since 1.15
     */
    PluginOptions(): Record<string, any>;
    /**
     * Per-plugin persistent data directory (`<data>/plugin-data/<id>`), strictly scoped to this plugin.
     * @since 1.15
     */
    PluginDataDir(): string;
    /**
     * Per-plugin scratch temporary directory, strictly scoped to this plugin and cleaned up on app exit.
     * @since 1.15
     */
    TempDir(): string;
    /**
     * Reads a UTF-8 file confined strictly inside this plugin's `PluginDataDir` (or `TempDir` when `options.temp` is true). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @platform desktop
     * @since 1.22
     */
    ReadDataFileAsync(relPath: string, options?: DataFileOptions): Promise<string | null>;
    /**
     * Reads raw bytes confined strictly inside this plugin's `PluginDataDir` (or `TempDir` when `options.temp` is true). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @platform desktop
     * @since 1.22
     */
    ReadDataBytesAsync(relPath: string, options?: DataFileOptions): Promise<Uint8Array | null>;
    /**
     * Atomically writes text or bytes inside this plugin's `PluginDataDir` (or `TempDir`), serialized per plugin under a combined 64 MiB quota across both persistent and temporary roots. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @platform desktop
     * @since 1.22
     */
    WriteDataFileAsync(relPath: string, content: string | Uint8Array, options?: DataFileOptions): Promise<WriteFileResult>;
    /**
     * Lists entries confined inside this plugin's `PluginDataDir` (or `TempDir`). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @platform desktop
     * @since 1.22
     */
    ListDataDirAsync(relPath?: string, options?: DataFileOptions): Promise<DirEntry[] | null>;
    /**
     * Deletes a file or empty directory confined inside this plugin's `PluginDataDir` (or `TempDir`). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @platform desktop
     * @since 1.22
     */
    DeleteDataFileAsync(relPath: string, options?: DataFileOptions): Promise<boolean>;
    /**
     * Sets the app's dock/taskbar badge count, or clears this plugin's badge when `null | undefined` or <= 0. Safe no-op on unsupported platforms.
     * @since 1.15
     */
    SetBadge(count?: number): void;
    /**
     * Fires in the app half during application shutdown before exit for synchronous cleanup and detached `Process.Spawn({ detached: true })` launches (long async work may not complete before exit).
     * @since 1.15
     */
    readonly BeforeQuit: Signal<[]>;
    /**
     * Fires with the remaining open host window count when a main host window closes.
     * @since 1.15
     */
    readonly HostWindowClosed: Signal<[number]>;
    /**
     * Returns the window's current route, recording a reactive dependency during renders.
     * @since 1.22
     */
    Route(): RouteInfo;
    /**
     * Fires whenever the window navigates to a different route or settings page.
     * @since 1.22
     */
    readonly RouteChanged: Signal<[RouteInfo]>;
    /**
     * Fires in the window half when the host window hides/minimizes (false) or becomes visible again (true).
     * @since 1.15
     */
    readonly VisibilityChanged: Signal<[boolean]>;
}

/** The clipboard, the system browser and file manager, and the clock. Both halves: `ctx.GetService("System")`. */
interface SystemService {
    /** Puts text on the clipboard. */
    CopyText(text: string): void;
    /**
     * Reads an image from the system clipboard into this plugin's `Images` store, returning its handle and pixel dimensions, or `null | undefined` when the clipboard has no image. Window half only. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability clipboard-read
     * @since 1.14
     */
    ClipboardImageAsync(): Promise<ClipboardImageResult | null>;
    /**
     * Reads plain text from the system clipboard (capped at 4 MiB), or `null | undefined` when empty. Window half only. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability clipboard-read
     * @since 1.22
     */
    ClipboardTextAsync(): Promise<string | null>;
    /** Opens a URL in the system's browser. */
    OpenExternal(url: string): void;
    /** Shows a path in the system's file manager. */
    Reveal(path: string): void;
    /** The wall clock in milliseconds since the Unix epoch. */
    Now(): number;
    /** The local time zone's offset from UTC in seconds, at that time. */
    UtcOffset(ms: number): number;
    /** A TCP port nothing listens on now on the loopback address, for a server or tunnel a plugin starts. `null | undefined` when the system has none. */
    FreePort(): number | null;
    /** A random version 4 UUID from the system's secure source, for passwords and tokens. */
    RandomId(): string;
    /**
     * Opens a file or folder confined to the active workspace, this plugin's data dir, or this plugin's temp dir using the OS default application.
     * @since 1.15
     */
    OpenPath(path: string): boolean;
}

/** System notifications that follow the user's notification settings. Both halves: `ctx.GetService("Notifications")`. */
interface NotificationsService {
    /** Shows a notification when the window is not in front. */
    Notify(spec: NotificationSpec): void;
}

/** Files in the workspace and the apps that open them. Both halves: `ctx.GetService("Workspace")`. */
interface WorkspaceService {
    /** Reads a UTF-8 text file strictly confined within the active local workspace (bounded to 32 MiB). Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    ReadFileAsync(path: string): Promise<ReadResult>;
    /**
     * Saves content as a file in the downloads folder. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     */
    SaveDownloadAsync(name: string, content: string): Promise<SaveResult>;
    /** Opens a file for `ui.codeView`. */
    OpenDocument(path: string): CodeDocument;
    /** Opens a folder for `ui.fileTree`. */
    OpenTree(directory: string): FileTreeModel;
    /** The installed apps that can open a path. */
    OpenInApps(): OpenInApp[];
    /**
     * Opens a path in one of those apps.
     * @capability workspace-write
     */
    OpenIn(appId: string, path: string): void;
    /** A path inside a workspace folder, relative to it with `/` between parts; `null | undefined` for a path outside it. A relative path stays as it is. */
    Relative(path: string, directory: string): string | null;
    /** Opens workspace file `path` in a tab of the session's side region, leaving the keyboard where it was. */
    OpenFile(sessionId: string, path: string, options?: OpenFileOptions): void;
    /**
     * Atomically writes text or binary content to a path confined within the active workspace. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     * @since 1.14
     */
    WriteFileAsync(path: string, content: string | Uint8Array, opts?: WriteFileOptions): Promise<WriteFileResult>;
    /**
     * Lists entries in a directory confined within the active workspace (defaults to the workspace root). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    ListDirAsync(path?: string): Promise<DirEntry[]>;
    /**
     * Returns file metadata for a path confined within the active workspace. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    StatAsync(path: string): Promise<StatResult>;
    /**
     * Searches files in the active workspace using the host file index. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    SearchFilesAsync(query: string, opts?: SearchFilesOptions): Promise<string[]>;
    /**
     * Opens the native file picker and returns chosen path(s), or `null | undefined` if cancelled. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    PickFileAsync(opts?: PickFileOptions): Promise<string[] | null>;
    /**
     * Opens the native folder picker and returns the chosen directory path, or `null | undefined` if cancelled. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    PickDirectoryAsync(opts?: PickDirectoryOptions): Promise<string | null>;
    /**
     * Watches a file or directory confined within the active workspace for on-disk changes.
     * @since 1.14
     */
    WatchPath(path: string): WatchHandle;
    /**
     * Creates a directory strictly confined within the active local workspace. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     * @since 1.15
     */
    CreateDirAsync(path: string, opts?: CreateDirOptions): Promise<WriteFileResult>;
    /**
     * Deletes a file or directory strictly confined within the active local workspace (refuses deleting the workspace root). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     * @since 1.15
     */
    DeleteFileAsync(path: string, opts?: DeleteFileOptions): Promise<WriteFileResult>;
    /**
     * Renames or moves a file or directory with both paths strictly confined within the active local workspace. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     * @since 1.15
     */
    RenameFileAsync(from: string, to: string, opts?: RenameFileOptions): Promise<WriteFileResult>;
    /**
     * Reads a binary file strictly confined within the active local workspace as a `Uint8Array` (bounded to 32 MiB). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    ReadBytesAsync(path: string): Promise<Uint8Array | null>;
    /**
     * Opens the native Save-As dialog to save text or binary content. Returns false if cancelled or failed. Window half only. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability workspace-write
     * @since 1.15
     */
    SaveFileAsAsync(name: string, content: string | Uint8Array): Promise<boolean>;
    /** Fires with a workspace path after it changes on disk. */
    readonly FileChanged: Signal<[string]>;
    /**
     * Fires when a workspace or project is removed from the sidebar or server.
     * @since 1.15
     */
    readonly Removed: Signal<[WorkspaceRemoved]>;
}

/** Session changes for `ui.diffView` and read-only workspace change summaries. The window half only: `ctx.GetService("Diff")`. */
interface DiffService {
    /** Opens a set of changes. */
    Open(spec: DiffOpenSpec): DiffDocument;
    /** The mode diffs draw in now. A `SetMode` or `ui.diffView` `mode` change lands with a later frame, so what sizes around the diff reads this to change with it. */
    Mode(): DiffMode;
    /** Draws every diff in `mode`. */
    SetMode(mode: DiffMode): void;
    /**
     * Read-only summary of the active session's (or `sessionId`'s) changed file count, line totals, status, and dirty flag.
     * @since 1.14
     */
    Summary(sessionId?: string): DiffSummary;
    /**
     * Read-only list of changed files for the active session (or `sessionId`).
     * @since 1.14
     */
    Files(sessionId?: string): DiffFile[];
    /**
     * Creates an in-memory custom `DiffDocument` from before/after file texts for rendering in `ui.diffView`.
     * @since 1.15
     */
    FromFiles(files: CustomDiffFile[]): DiffDocument;
    /**
     * Parses a unified diff patch string into an in-memory custom `DiffDocument` for rendering in `ui.diffView`.
     * @since 1.15
     */
    FromPatch(patch: string): DiffDocument;
    /**
     * Fires when the active session's workspace changes, file list, or totals change.
     * @since 1.14
     */
    readonly Changed: Signal<[]>;
}

/**
 * Terminal sessions on the server, for `ui.terminalSurface`. Both halves: `ctx.GetService("Terminal")`.
 * @capability terminal
 */
interface TerminalService {
    /** Starts a terminal session. */
    Create(spec: TerminalSpec): PtySession;
    /** Reattaches to a running session by id. */
    Attach(id: string): PtySession | null;
    /** Session `sessionId`'s terminals in strip order. Until the server lists them, the stored tabs `open` names, hidden; after a list that failed, those tabs shown. */
    List(sessionId: string, open?: string[]): TerminalInfo[];
    /** This window can start terminals: its server has them and the window isn't read-only. */
    Available(): boolean;
    /** Starts a terminal in the session (the routed one by default) and opens its tab beside its others, or where Settings place a first one; it takes the keyboard. */
    New(sessionId?: string): void;
    /** `terminal.toggle`: a new terminal when the routed session has none; the active terminal's pane hides while its tab shows; otherwise its tab opens and takes the keyboard. */
    Toggle(): void;
    /** Makes terminal `id` the session's active one, and with `focus` gives it the keyboard. */
    Select(sessionId: string, id: string, focus: boolean): void;
    /** Shows session `sessionId`'s terminal tab, starting a terminal when `newTerminal` or it has none, and leaves the keyboard where it was. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    OpenAsync(sessionId: string, newTerminal?: boolean): Promise<TerminalOpened>;
}

/**
 * Pages in this window's embedded browser, each a tab of a session's side region. The window half only: `ctx.GetService("Browser")`.
 * @capability embeds
 * @platform desktop
 */
interface BrowserService {
    /** Opens a page in a new tab of a session's side region, and returns it once its tab is there, or `null` when unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    OpenAsync(spec: BrowserOpenSpec): Promise<BrowserTab | null>;
    /** Session `sessionId`'s open pages, oldest first; without a session, every open page. */
    Tabs(sessionId?: string): BrowserTab[];
    /** An open page by id. */
    Get(id: string): BrowserTab | null;
    /** The pages of the stored tabs `open` names, in that order, for a panel's `list`. */
    List(sessionId: string, open?: string[]): BrowserTabInfo[];
    /** The page a session shows: its selected browser tab, else its newest open page, else the page the engine shows. */
    Active(sessionId: string): BrowserTab | null;
    /** The page whose tab is selected in a session's open side region (the routed session by default). */
    Selected(sessionId?: string): BrowserTab | null;
    /** The routed session's selected page while the keyboard is in its pane: its page, or a field of this plugin's. */
    Focused(): BrowserTab | null;
    /** Pages can open here: this build has a browser engine for its platform. */
    Available(): boolean;
    /** Where the browser engine stands. */
    Engine(): BrowserEngine;
    /** Normalizes a URL for `sessionId`'s URL policy (adding `http://` or `https://` when omitted), or raises the agent refusal message when the URL is not supported. */
    NormalizeUrl(url: string, sessionId?: string): string;
    /** A page is likely to open within `seconds` (5 by default, at most 60): the pointer is on a launcher for one, or an agent that uses the browser starts a turn. The engine's process starts now, so the page doesn't wait for it, and stops again once `seconds` pass with no page opened; a later call's `seconds` replace the earlier's. Does nothing while a page is open or the engine runs, and never downloads it: call it on a sign of intent, not at launch or on a timer. */
    Prepare(seconds?: number): void;
    /** Fires with a page's id when its address, title or loading changes, or it closes. */
    readonly Changed: Signal<[string]>;
    /** Fires when the element picker picks an element. */
    readonly Picked: Signal<[BrowserPick]>;
}

/** The active session's or draft's composer. The window half only: `ctx.GetService("Composer")`. */
interface ComposerService {
    /** Puts a pill at the caret, with a space on each side, and gives the composer the keyboard. */
    InsertPill(id: string, label: string): void;
    /**
     * Whether the current screen has a composer (a draft or a root session).
     * @since 1.5
     */
    Active(): boolean;
    /**
     * The composer's workspace folder (the active session's, or the draft's).
     * @since 1.5
     */
    Directory(): string;
    /**
     * The model currently selected in the composer, when listed in the model catalog.
     * @since 1.5
     */
    Model(): ComposerModel | null;
    /**
     * Which composer picker overlay is currently open, or `null | undefined` when none is open.
     * @since 1.5
     */
    Picker(): ComposerPicker | null;
    /**
     * Fires when a composer picker opens or closes, with the open picker kind or `null | undefined`.
     * @since 1.5
     */
    readonly PickerChanged: Signal<[ComposerPicker | undefined]>;
    /**
     * Reads the active session or draft composer's text.
     * @since 1.14
     */
    Text(): string;
    /**
     * Replaces the active composer's text.
     * @since 1.14
     */
    SetText(text: string): void;
    /**
     * Inserts text at the current caret in the active composer.
     * @since 1.14
     */
    InsertText(text: string): void;
    /**
     * Focuses the active composer input.
     * @since 1.14
     */
    Focus(): void;
    /**
     * Switches the active composer's selected model and optional variant.
     * @since 1.14
     */
    SetModel(providerId: string, modelId: string, variant?: string): void;
    /**
     * Whether the active composer can currently accept a quote card.
     * @since 1.14
     */
    Quotable(): boolean;
    /**
     * Attaches a quote card to the active composer.
     * @since 1.14
     */
    AttachQuote(spec: ComposerQuoteSpec): void;
    /**
     * Fires with the new text when the active composer's text changes.
     * @since 1.14
     */
    readonly TextChanged: Signal<[string]>;
    /**
     * Displays inline ghost text in the active composer without shifting layout height. Auto-clears on text edits and hides during IME composition.
     * @since 1.15
     */
    SetGhostText(text?: string, opts?: GhostTextOptions): void;
    /**
     * Clears this plugin's inline composer ghost text.
     * @since 1.15
     */
    ClearGhostText(): void;
    /**
     * Whether the active composer input currently holds keyboard focus.
     * @since 1.15
     */
    Focused(): boolean;
    /**
     * Whether the active composer input is currently in an IME composition.
     * @since 1.15
     */
    Composing(): boolean;
    /**
     * Fires when the active composer gains or loses keyboard focus.
     * @since 1.15
     */
    readonly FocusChanged: Signal<[boolean]>;
    /**
     * Sets the active model's variant (or resets to default when `null | undefined`/empty), returning false if the variant is unsupported for the active model.
     * @since 1.15
     */
    SetVariant(variant?: string): boolean;
    /**
     * Returns the active composer's current prompt delivery mode (`"send"`, `"steer"`, or `"queue"`), or `null | undefined` when no composer is active.
     * @since 1.15
     */
    Delivery(): ComposerDelivery | null;
    /**
     * Attaches a file or line-range comment card to the active composer, returning its attachment id or `null | undefined`.
     * @since 1.15
     */
    AttachFile(spec: ComposerFileAttachmentSpec): string | null;
    /**
     * Attaches a structured note card to the active composer, returning its attachment id or `null | undefined`.
     * @since 1.15
     */
    AttachNote(spec: ComposerNoteAttachmentSpec): string | null;
    /**
     * Updates an existing composer attachment's comment or preview by id.
     * @since 1.15
     */
    UpdateAttachment(id: string, patch: ComposerAttachmentPatch): boolean;
    /**
     * Removes a composer attachment by id.
     * @since 1.15
     */
    DetachAttachment(id: string): boolean;
    /**
     * Sends a single composer attachment immediately using the active delivery mode without clearing the draft.
     * @capability server-write
     * @since 1.15
     */
    SendAttachment(id: string): boolean;
    /**
     * True when the active draft has no text, files, quotes, or notes. Files still loading or uploading count as attachments.
     * @since 1.22
     */
    IsEmpty(): boolean;
    /**
     * The currently selected composer agent name, if any.
     * @since 1.22
     */
    Agent(): string | null;
    /**
     * Selects a composer agent by name. Returns true when the agent exists in the catalog.
     * @since 1.22
     */
    SetAgent(agent: string): boolean;
    /**
     * The composer's active selection range in 0-based UTF-16 code-unit offsets.
     * @since 1.22
     */
    Selection(): EditorSelection;
    /**
     * Sets the composer's selection range in 0-based UTF-16 code-unit offsets.
     * @since 1.22
     */
    SetSelection(anchor: number, focus: number): boolean;
    /**
     * Scrolls the composer field so the caret is visible.
     * @since 1.22
     */
    RevealCaret(): void;
    /**
     * Fires non-blockingly when a prompt is submitted from the composer.
     * @since 1.22
     */
    readonly Submitted: Signal<[ComposerSubmittedEvent]>;
}

/**
 * Office documents laid out and drawn by the host, each on a thread of its own. The window half only: `ctx.GetService("Office")`.
 * @platform desktop
 */
interface OfficeService {
    /** Reads a file of the session's folder `directory` through the server and, when its bytes are a zip archive, opens and lays it out as `kind`. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    OpenAsync(path: string, directory: string, kind: OfficeKind): Promise<OfficeFile>;
    /** Grows with every change its views draw: pages laid out, zoom, a sheet's frame. Read in a render, it redraws as it grows. */
    Version(document: OfficeDocument): number;
    /** Shows a workbook's sheet `index`, from 1. */
    SetSheet(document: OfficeDocument, index: number): void;
    /** The workbook's sheet on show, from 1: the one `Office.SetSheet` chose, or the one a link in the sheet went to. Reading it redraws the caller when it changes. */
    Sheet(document: OfficeDocument): number;
    /** Releases it and ends its thread. */
    Close(document: OfficeDocument): void;
}

/**
 * The app's own updates (Desktop's `Updater` IPC). The host checks, downloads and verifies on its own schedule; a plugin draws where it stands and asks for a check or the install. Both halves: `ctx.GetService("Updater")`.
 * @tier bundled
 * @platform desktop
 */
interface UpdaterService {
    /** Where it stands; `null | undefined` when no updater runs in this build. Read in a render, it redraws as it moves. */
    State(): UpdaterState | null;
    /** Checks for a newer version now, joining a check already running, and resolves with the state the check settled on: `up-to-date`, `ready`, `download-required`, `error`, or the work under way. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    CheckAsync(): Promise<UpdaterState>;
    /** Restarts into the ready version, or opens a required download's page: resolves with `null | undefined` once it handed off (a restart then quits the app on its own), else why it could not. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    InstallAsync(): Promise<string | null>;
    /** Fires with each new state. */
    readonly StateChanged: Signal<[UpdaterState | undefined]>;
}

/** Process and developer diagnostics. Perf and PerfControl are available on every build channel; they target a window half only. Memory and Metrics remain local/beta tools. Existing methods retain their individual availability. Both halves: `ctx.GetService("Diagnostics")`. */
interface DiagnosticsService {
    /**
     * The process's memory counters.
     * @channel local, beta
     */
    Memory(): Record<string, any> | null;
    /**
     * A plugin's live costs. Defaults to this plugin.
     * @channel local, beta
     */
    Metrics(pluginId?: string): PluginMetrics | null;
    /** The ids of the plugins running in this window, for a console's target. */
    Plugins(): string[];
    /** A developer setting: an experiment (`sources.enabled` `"on"` or `"off"`, `sources.icons` `"site"` or `"letters"`), the animation clock (`speed` a number, `slow` a boolean), the tuning panel (`knobs` a boolean), or memory diagnostics (`memoryLog` `"off"`, `"on"`, or `"env"` when the environment turned them on for this launch), and the layout tools: `direction` (`"ltr"` or `"rtl"`, the window's layout direction) and `forceFocus` (a boolean: every control draws its keyboard focus ring). Read in a render, it redraws as the setting changes. */
    Get(name: string): any;
    /** Changes a setting `Get` reads (`memoryLog` takes a boolean and keeps it across launches; `direction` overrides the language's direction for this launch, and setting the language's own direction drops the override), or opens a developer tool: `components` the components lab. */
    Set(name: string, value: any): void;
    /** Captures heap snapshots in a new folder in the downloads folder: the app's own server's snapshot, where the memory is per process (`memory.json`), and `manifest.json`, written last. `path` is the folder; `error` says why nothing was captured, or which snapshot failed. Every build offers it. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    HeapSnapshotAsync(): Promise<SaveResult>;
    /**
     * Reads the current window's last published snapshot, with a separate process-memory view. Collection is gated by the host on whether the built-in performance monitor is currently displayed in a visible window's `window.bottom` or `window.right` slot across any route or popped-out Settings window; calling Perf() never starts collection or samples the OS on its own. An app half or missing window returns null. A valid window with no samples returns empty history, not null.
     * @since 1.16
     */
    Perf(): PerfSnapshot | null;
    /**
     * For this window only; restricted to built-in plugins (non-built-in plugins receive noWindow). capture requires live, armed or frozen; clear takes no argument and preserves capture mode; extra trailing arguments return invalidArgument. Returns queued for an accepted request (not a completed mutation); invalidAction, invalidArgument or noWindow enqueue nothing. Does not open a panel, start a hidden sampler, reset process history, or change another window.
     * @tier privileged
     * @since 1.16
     */
    PerfControl(action: PerfAction, arg?: PerfCapture): PerfControlResult;
    /**
     * Reads a compact scalar summary of the current window's last published performance snapshot, omitting `frames[]`, `recentBreaches[]`, per-stage `exclusiveMs` maps, and `process.samples[]`. Designed for 4 Hz rendering alongside native `ui.perfChart` GPU vector nodes. Shares the exact same gating as `Diagnostics.Perf()`.
     * @since 1.19
     */
    PerfSummary(): PerfSummary | null;
    /**
     * Exports this window's rolling performance capture (`rune.perf.v1` JSON) to the downloads folder (or triggers a browser download on web). Restricted to the bundled `perf` window half; rejects headless runs and concurrent exports in the same window. `path` is the saved filename; `error` explains why nothing was written. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @tier privileged
     * @since 1.18
     */
    PerfExportAsync(): Promise<SaveResult>;
}

/**
 * Display sleep. Both halves: `ctx.GetService("Power")`.
 * @capability power
 * @platform desktop
 */
interface PowerService {
    /** Keeps the display awake until the lock is released or the plugin goes away. */
    KeepAwake(reason?: string): PowerLock;
}

/** QR codes. Both halves: `ctx.GetService("Qr")`. */
interface QrService {
    /** Encodes text as UTF-8 bytes at low error correction, in the smallest version that fits. */
    Encode(text: string): QrCode;
}

/**
 * Credential prompts from child processes such as `ssh`. The app half only: `ctx.GetService("Askpass")`.
 * @capability process
 * @platform desktop
 */
interface AskpassService {
    /** Starts a loopback prompt endpoint. */
    Listen(): AskpassListener;
}

/** Images for `ui.image`: loaded from a source or handed over, decoded off the UI thread by the window's image cache (PNG and APNG, JPEG, GIF, WebP, BMP, ICO, AVIF, ICNS and SVG). The window half only: `ctx.GetService("Images")`. */
interface ImagesService {
    /** The image at `src`, loading off the UI thread: an `https:` or `http:` URL, fetched as a browser loads an image (no credentials, 15 s, at most 8 MB); a path from `/`, read from the window's server with its sign-in (`/api/...`); a `data:` URL; or a file of the plugin's own folder by its relative path (`icons/logo.svg`). The same source is the same image, and its state is shared: one that failed fails again at once. `Images.State` says where it stands. Since 1.15, pass `opts.maxSize` to downscale large raster images off the UI thread. */
    Load(src: string, opts?: ImageLoadOptions): ImageId;
    /**
     * Loads a local image file strictly confined within the active workspace directly off disk (optionally downscaled via `opts.maxSize`), or `null | undefined` if unavailable.
     * @since 1.15
     */
    LoadWorkspace(path: string, opts?: ImageLoadOptions): ImageId | null;
    /** Where the image stands. Read in a render, it redraws as the image lands or fails. */
    State(image: ImageId): ImageState;
    /** Whether the `ui.video` playing `src` can't play: its box then shows what's behind it. Read in a render, it redraws when the clip fails; a render memoized with `view.Memo` should put it in the memo's version, as with `Images.State`. */
    VideoFailed(src: string): boolean;
    /** A PNG, JPEG, GIF or WebP image, decoded off the UI thread. `null | undefined` when refused. */
    FromEncoded(data: Uint8Array | string): ImageId | null;
    /** An SVG image. */
    FromSvg(svg: string): ImageId | null;
    /** Straight-alpha RGBA8 pixels. */
    FromRgba(pixels: Uint8Array | string, width: number, height: number): ImageId | null;
    /**
     * Allocates an updatable RGBA8 GPU frame surface for live streaming (`Images.UpdateRgba`). `null | undefined` when refused.
     * @since 1.14
     */
    CreateSurface(width: number, height: number): ImageId | null;
    /**
     * Updates an existing RGBA image or surface in place without allocating a new ID, uploading the new frame on the next tick. Returns true on success.
     * @since 1.14
     */
    UpdateRgba(image: ImageId, pixels: Uint8Array | string, width: number, height: number): boolean;
    /**
     * Patches a sub-rectangle `[x, y, width, height]` of RGBA8 bytes into an existing surface by copying and resubmitting the updated full frame (not a partial GPU upload). Returns `false` without mutating the surface when bounds overflow or existing pixel readback is unavailable.
     * @since 1.22
     */
    UpdateRgbaRect(image: ImageId, x: number, y: number, width: number, height: number, bytes: Uint8Array | string): boolean;
    /**
     * Decodes encoded PNG/JPEG/WebP/GIF image bytes off the UI thread and uploads the RGBA8 frame into existing surface `image`. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.22
     */
    UpdateEncodedAsync(image: ImageId, bytes: Uint8Array | string): Promise<boolean>;
    /** Frees an image once nothing draws it. */
    Release(image: ImageId): void;
}

/** Native hardware-accelerated video playback controllers for `ui.video`. Handles are released automatically when the plugin disposes or reloads. The window half only: `ctx.GetService("Video")`. */
interface VideoService {
    /**
     * Opens a video from an `http:`/`https:` URL, server path (`/api/...`), plugin-relative file, or workspace-confined file and returns a playback handle, or `null | undefined` when the per-plugin handle cap is reached.
     * @since 1.14
     */
    Open(src: string, opts?: VideoOpenOptions): VideoId | null;
    /**
     * Starts or resumes playback.
     * @since 1.14
     */
    Play(video: VideoId): void;
    /**
     * Pauses playback.
     * @since 1.14
     */
    Pause(video: VideoId): void;
    /**
     * Seeks playback to `seconds`.
     * @since 1.14
     */
    Seek(video: VideoId, seconds: number): void;
    /**
     * Sets playback speed for this video (1 is normal), including while loading.
     * @since 1.23
     */
    SetRate(video: VideoId, rate: number): void;
    /**
     * Mutes or unmutes audio.
     * @since 1.14
     */
    SetMuted(video: VideoId, muted: boolean): void;
    /**
     * Sets audio gain in `[0, 1]`.
     * @since 1.14
     */
    SetVolume(video: VideoId, volume: number): void;
    /**
     * Enables or disables end-of-stream looping.
     * @since 1.14
     */
    SetLoop(video: VideoId, looping: boolean): void;
    /**
     * Returns the handle's playback state and metadata. Reading it in a render redraws when state or metadata changes.
     * @since 1.14
     */
    State(video: VideoId): VideoState;
    /**
     * Stops and releases a video handle immediately.
     * @since 1.14
     */
    Release(video: VideoId): void;
    /**
     * Fires with the handle ID whenever an open video's playback state or metadata changes.
     * @since 1.14
     */
    readonly Changed: Signal<[VideoId]>;
}

/** Bidirectional audio: clip and in-memory buffer playback, cross-platform system TTS, and supervised microphone capture. The window half only: `ctx.GetService("Audio")`. */
interface AudioService {
    /**
     * Speaks `text` using the OS speech synthesizer (macOS `say`, Windows `System.Speech`, Linux `spd-say`/`espeak-ng`). Cancels any prior utterance. Returns true if speech completed, false if cancelled or unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    SpeakAsync(text: string, opts?: AudioSpeakOptions): Promise<boolean>;
    /**
     * Immediately stops any in-progress speech utterance started by this plugin.
     * @since 1.14
     */
    StopSpeaking(): void;
    /**
     * Lists installed OS text-to-speech voices (empty on web builds). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    VoicesAsync(): Promise<AudioVoice[]>;
    /**
     * Plays an audio clip from an `http:`/`https:` URL, server path, plugin-relative file, or workspace-confined file until it ends or is stopped. Returns true if playback completed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    PlayFileAsync(src: string, opts?: AudioPlayOptions): Promise<boolean>;
    /**
     * Plays in-memory audio bytes (WAV, MP3, OGG, M4A, FLAC, or raw PCM16; up to 32 MiB) without writing to the workspace. Returns true if playback completed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    PlayBytesAsync(bytes: Uint8Array | string, mime: string, opts?: AudioPlayOptions): Promise<boolean>;
    /**
     * Pauses active audio clip playback started by this plugin.
     * @since 1.15
     */
    Pause(): void;
    /**
     * Resumes paused audio clip playback started by this plugin.
     * @since 1.15
     */
    Resume(): void;
    /**
     * Immediately stops any active audio clip playback started by this plugin.
     * @since 1.14
     */
    Stop(): void;
    /**
     * Sets playback gain (`0.0`..`1.0`, clamped) on the active audio clip owned by this plugin (no-op on platforms whose clip backend lacks live gain control).
     * @since 1.22
     */
    SetVolume(volume: number): void;
    /**
     * Reads this plugin's active or paused clip on macOS and Windows. Returns nothing while preparing the player or when unavailable. Does not subscribe to updates.
     * @since 1.23
     */
    Position(): AudioPosition | null;
    /**
     * Moves to a position in seconds without changing play or pause. No effect when `Audio.Position` is unavailable.
     * @since 1.23
     */
    Seek(seconds: number): void;
    /**
     * Sets playback speed for the current clip (1 is normal). No effect when `Audio.Position` is unavailable.
     * @since 1.23
     */
    SetRate(rate: number): void;
    /**
     * Lists available microphone input devices (empty on web builds). Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    ListInputDevicesAsync(): Promise<AudioInputDevice[]>;
    /**
     * Starts supervised microphone capture and returns a capture handle, or `null | undefined` when unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @capability microphone
     * @since 1.15
     */
    StartCaptureAsync(opts?: AudioCaptureOptions): Promise<AudioCaptureHandle | null>;
}

/** The plugin's own messages in the interface language, and numbers, dates and lists written the way the app writes them. A plugin's catalogs are `locales/<id>.json` in its folder: flat objects of message keys, the app's format. Both halves: `ctx.GetService("I18n")`. */
interface I18nService {
    /** Message `key` in the interface language, else in `locales/en.json`, else the key itself. `{{name}}` placeholders take `args`, and a missing one reads empty. With a number `args.count`, the form `key.<category>` for the count's plural category is used when the catalog has it, else `key.other`, else `key`. */
    T(key: string, args?: Record<string, any>): string;
    /** The interface language's catalog, or the English one, has message `key`. */
    Has(key: string): boolean;
    /** The interface language. */
    Locale(): LocaleInfo;
    /** Which way the interface language reads. Lay out rows from the reading start; the host mirrors its own layout. */
    Direction(): TextDirection;
    /** The plural category the interface language uses for `count`. */
    Plural(count: number): PluralCategory;
    /** `value` with the language's digits, separators and signs. */
    Number(value: number, format?: NumberFormat): string;
    /** The moment `ms` (milliseconds since the Unix epoch) in local time, in `style`. */
    Date(ms: number, style: DateStyle): string;
    /** A relative time: `-3, "day"` reads "3 days ago", `2, "hour"` "in 2 hours". */
    RelativeTime(value: number, unit: TimeUnit): string;
    /** "today", "yesterday" or "tomorrow" for 0, -1 and 1 days from today, in the language. `null | undefined` for other days. */
    RelativeDay(days: number): string | null;
    /** Items joined as the language's long conjunction: "a, b, and c". */
    List(items: string[]): string;
    /** Fires as the interface language changes. Everything drawn redraws on its own; connect for state you keep. */
    readonly Changed: Signal<[LocaleInfo]>;
}

/**
 * Client WebSocket connections off the UI thread. Both halves: `ctx.GetService("WebSocket")`.
 * @capability network
 */
interface WebSocketService {
    /**
     * Opens a WebSocket connection to a `ws://` or `wss://` URL.
     * @since 1.14
     */
    Connect(url: string, opts?: WsConnectOptions): WebSocketHandle;
}

/** Server plugin inventory and package update administration. Both halves: `ctx.GetService("Plugins")`. */
interface PluginsService {
    /**
     * Lists plugins loaded by the active server (optionally scoped to `dir`). Returns an empty list if unsupported, offline, or failed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.14
     */
    ListAsync(dir?: string): Promise<ServerPluginInfo[]>;
    /**
     * Checks one or all package plugins for available updates. Returns an empty list if unsupported, offline, or failed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @tier bundled
     * @since 1.14
     */
    CheckUpdatesAsync(target?: string): Promise<ServerPluginInfo[]>;
    /**
     * Installs updates for the given package targets and reloads affected locations. Returns false when `targets` is empty, unsupported, offline, or failed. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @tier bundled
     * @since 1.14
     */
    UpdateAsync(targets: string[]): Promise<boolean>;
}

/**
 * Isolated live web surfaces owned by this plugin (parity with Desktop's `ctx.embeds.View`). Each embed runs in a private context with no access to user cookies, history, extensions or workspace files, and is closed automatically on plugin dispose or reload. The window half only: `ctx.GetService("Embeds")`.
 * @capability embeds
 * @platform desktop
 */
interface EmbedsService {
    /** Whether the host's web embed engine is available on this build and platform. */
    Available(): boolean;
    /** Creates an isolated embedded web surface and returns its opaque embed id. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    CreateAsync(opts?: EmbedCreateOptions): Promise<string>;
    /** Navigates embed `id` to `url` after enforcing URL policy (`https://`, loopback `http://`, `about:blank`, or `data:text/html`). */
    Navigate(id: string, url: string): void;
    /** Reloads embed `id`. */
    Reload(id: string): void;
    /** Navigates embed `id` back in its own history. */
    Back(id: string): void;
    /** Navigates embed `id` forward in its own history. */
    Forward(id: string): void;
    /** Closes embed `id` and frees its backing web surface. */
    Close(id: string): void;
    /** Current status, URL, title, loading, history and error state of embed `id`. */
    State(id: string): EmbedState;
    /** Evaluates JavaScript inside this plugin's own embed `id` and returns the JSON-serializable result. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    EvalAsync(id: string, js: string): Promise<any>;
    /**
     * Injects a scoped stylesheet into this plugin's own embed `id` and returns an opaque `cssKey` for `RemoveCss` (or `null | undefined` if unavailable).
     * @since 1.15
     */
    InsertCss(id: string, css: string): string | null;
    /**
     * Removes a previously injected stylesheet identified by `cssKey` from embed `id`.
     * @since 1.15
     */
    RemoveCss(id: string, cssKey: string): void;
    /**
     * Dispatches a JSON-serializable message into this plugin's own embed `id` as an `opencode:message` CustomEvent.
     * @since 1.15
     */
    PostMessage(id: string, payload: any): boolean;
    /**
     * Captures a screenshot of this plugin's own embed `id` into the plugin's `Images` store and returns its `ImageId`, or `null | undefined` if unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    CaptureAsync(id: string): Promise<ImageId | null>;
    /** Fires with an embed's id when its status, URL, title, loading state or error changes. */
    readonly Changed: Signal<[string]>;
    /**
     * Fires with `(embedId, payload)` when the page inside this plugin's own embed posts a message via `window.opencode.postMessage(payload)`.
     * @since 1.15
     */
    readonly Message: Signal<[string, any]>;
}

/**
 * Floating and auxiliary Rune windows contributed by this plugin through `ctx.AddWindow`. The window half only: `ctx.GetService("Windows")`.
 * @capability windows
 * @platform desktop
 */
interface WindowsService {
    /** Opens (or focuses and updates) this plugin's contributed window `id`. */
    Open(id: string, opts?: WindowOpenOptions): void;
    /** Closes this plugin's auxiliary window `id`. */
    Close(id: string): void;
    /** Whether this plugin's auxiliary window `id` is currently open. */
    IsOpen(id: string): boolean;
    /** Updates the title of this plugin's auxiliary window `id`. */
    SetTitle(id: string, title: string): void;
    /** Updates whether this plugin's auxiliary window `id` stays above normal windows. */
    SetAlwaysOnTop(id: string, alwaysOnTop: boolean): void;
    /** Brings this plugin's open auxiliary window `id` to the front. */
    Focus(id: string): void;
    /** Every window contributed by this plugin, with its current title, open state and focus state. */
    List(): WindowInfo[];
    /**
     * Returns geometry, work area, and scale factor for every connected OS display.
     * @since 1.22
     */
    Displays(): DisplayInfo[];
    /**
     * Returns the owning parent window's current outer position and content size, or `null | undefined` when unavailable.
     * @since 1.22
     */
    ParentBounds(): WindowBounds | null;
    /** Fires with a window's id when its open, title, always-on-top or focus state changes. */
    readonly Changed: Signal<[string]>;
}

/** Read-only session timeline turns, visible message anchor tracking, and programmatic scroll navigation. The window half only: `ctx.GetService("Timeline")`. */
interface TimelineService {
    /** Returns ordered user and assistant turn summaries for the active or specified session. */
    Turns(sessionId?: string): TurnSummary[];
    /** Returns the message id currently anchored or visible at the top of the active session timeline. */
    ActiveMessage(): string | null;
    /** Scrolls the session timeline to `messageId` (switching to `sessionId` when known, paging older history, and applying sticky-header clearance and optional pulse highlight). Returns false when `messageId` is empty or `sessionId` is unknown. */
    ScrollToMessage(sessionId: string, messageId: string, opts?: TimelineScrollOptions): boolean;
    /** Fires when the active session's turn list changes. */
    readonly Changed: Signal<[]>;
    /** Fires with the new visible anchor message id (or `null | undefined`) when the active timeline anchor changes. */
    readonly ActiveMessageChanged: Signal<[string | undefined]>;
}

/** Inline draft line comments unified with the host's code and diff comment store. The window half only: `ctx.GetService("Comments")`. */
interface CommentsService {
    /** Lists draft comments on the active session, optionally filtered to `file`. */
    List(file?: string): DraftComment[];
    /** Adds a draft line comment on the active session and attaches its card to the composer, returning its id. */
    Add(spec: DraftCommentSpec): string | null;
    /** Updates the text of draft comment `id` on the active session. */
    Update(id: string, comment: string): boolean;
    /** Removes draft comment `id` from the active session and its composer card. */
    Remove(id: string): boolean;
    /** Returns the id of the currently focused or active draft comment on the active session. */
    Focused(): string | null;
    /** Focuses and reveals draft comment `id` (or clears focus when `null | undefined`). */
    SetFocused(id?: string): void;
    /** Fires when the active session's draft comments or focused comment changes. */
    readonly Changed: Signal<[]>;
}

/** Custom WGSL fragment shaders (desktop, requires the high-impact `shaders` capability) and zero-layer `ColorMatrix` filters (desktop and `wasm32`). Active window shaders and filters survive dormant VM sleep and are automatically reaped on reload, disable, or window close. The window half only: `ctx.GetService("Shaders")`. */
interface ShadersService {
    /**
     * Registers a WGSL fragment shader (max 64 KiB; `entryPoint` ASCII identifier <= 128 chars, default `"fs_main"`; max 16 per plugin). Returns `null` if rejected or on `wasm32`.
     * @capability shaders
     * @platform desktop
     * @since 1.22
     */
    Create(source: string, entryPoint?: string): string | null;
    /**
     * Loads a bundled `.wgsl` file from this plugin's own folder/archive and registers it with the same limits as `Create`.
     * @capability shaders
     * @platform desktop
     * @since 1.22
     */
    Load(relPath: string, entryPoint?: string): string | null;
    /**
     * Releases a shader owned by this plugin and withdraws any active `SetWindowShader` referencing it.
     * @capability shaders
     * @platform desktop
     * @since 1.22
     */
    Release(id: string): boolean;
    /**
     * Returns the shader's asynchronous GPU compilation status (`"pending"`, `"ready"`, `"failed"`, or `"missing"`), recording a reactive dependency during renders.
     * @capability shaders
     * @platform desktop
     * @since 1.22
     */
    Status(id: string): ShaderStatus;
    /**
     * Allocates a live 64-float uniform block (16 `vec4<f32>` slots, max 64 blocks per plugin) for zero-rebuild GPU updates. Non-finite values become `0`.
     * @platform desktop
     * @since 1.22
     */
    Uniforms(values?: number[]): string | null;
    /**
     * Updates floats in a live uniform block starting at `offset` (default `0`, clamped to 64 floats) with zero view rebuilds.
     * @platform desktop
     * @since 1.22
     */
    SetUniforms(id: string, values: number[], offset?: number): boolean;
    /**
     * Releases a live uniform block owned by this plugin.
     * @platform desktop
     * @since 1.22
     */
    ReleaseUniforms(id: string): boolean;
    /**
     * Attaches a custom WGSL shader to a shell region (`window`, `content`, `sidebar`, or `timeline`). Highest `order` wins per target; no-op on `wasm32`.
     * @capability shaders
     * @platform desktop
     * @since 1.22
     */
    SetWindowShader(target: ShaderTarget, spec: WindowShaderSpec): Contribution;
    /**
     * Attaches a zero-layer `ColorMatrix` filter to a shell region on desktop and `wasm32`. Targeting `"content"`, `"sidebar"`, or `"timeline"` requires no capability; targeting `"window"` requires `shaders` so an untrusted plugin cannot obscure the full window and Settings chrome. Multiple filters compose in ascending `order`.
     * @since 1.22
     */
    SetWindowFilter(target: ShaderTarget, filter: ColorFilterSpec, order?: number): Contribution;
}

/**
 * OS-backed encrypted secret storage (macOS Keychain, Windows Credential Manager, Linux Secret Service), namespaced per plugin (`opencode.plugin.<id>`) at the API boundary. Fail-closed: never falls back to plaintext files. Keys must match `[A-Za-z0-9._-]` (1..128 bytes, no leading `-`), and values are capped uniformly at 2560 bytes. Both halves: `ctx.GetService("Secrets")`.
 * @capability secrets
 */
interface SecretsService {
    /**
     * True when an OS keyring backend is available on this platform.
     * @since 1.15
     */
    Available(): boolean;
    /**
     * Reads a secret stored under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace (`opencode.plugin.<id>`), or `null | undefined` when absent or unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    GetAsync(key: string): Promise<string | null>;
    /**
     * Stores a secret (up to 2560 bytes) under `key` (`[A-Za-z0-9._-]`, 1..128 bytes) in this plugin's namespace. Returns false if unavailable, oversized, or refused. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    SetAsync(key: string, value: string): Promise<boolean>;
    /**
     * Deletes a secret stored under `key` in this plugin's namespace. Returns false if absent or unavailable. Async: returns a Promise (call with `await` from an async handler, task or signal callback).
     * @since 1.15
     */
    DeleteAsync(key: string): Promise<boolean>;
}

// Plugin contexts ---------------------------------------------------------------------------------

/** Lazy host services available in the window half (`const { Server, I18n } = ctx.services`). The app half alone has: Askpass. */
interface WindowServices {
    /** The sessions the app holds. */
    readonly Sessions: SessionsService;
    /** The server's model catalog. */
    readonly Models: ModelsService;
    /** The OpenCode server this window works with: the server of the session or draft it shows, so a panel in a tab from another server talks to that server. A path that starts with `local:` goes to the app's own server. In the app half, the app's own server. */
    readonly Server: ServerService;
    /** The servers the app lists. */
    readonly Servers: ServersService;
    /**
     * HTTP requests off the UI thread.
     * @capability network
     */
    readonly Http: HttpService;
    /**
     * Child processes the host supervises.
     * @capability process
     * @platform desktop
     */
    readonly Process: ProcessService;
    /** Values the host saves for this plugin in the app's database. Both halves and every window share one copy. Every value is in memory before the plugin's setup runs, so a read never waits and has the saved value. A `Set` changes the value at once; it reaches the disk within 250 ms, and always when a window hides or closes and when the app quits. Names starting `rune.` are the host's own. */
    readonly Store: StoreService;
    /** Typed values plugins share. A plugin may provide only ids under its own id. */
    readonly Contracts: ContractsService;
    /** The plugin console. `console.log`, `console.info`, `console.debug`, `console.warn`, and `console.error` write here too. */
    readonly Console: ConsoleService;
    /** Short messages in a corner of the window. From the app half, in the focused window. */
    readonly Toast: ToastService;
    /** This plugin's popovers. The host places them, moves focus and closes them. */
    readonly Popover: PopoverService;
    /** This plugin's modal dialogs and host prompt helpers. */
    readonly Dialog: DialogService;
    /**
     * This window's open session and draft tabs across all connected servers.
     * @since 1.14
     */
    readonly Tabs: TabsService;
    /** The app's own menus. */
    readonly Menu: MenuService;
    /** Panels, settings and drafts in this window. */
    readonly Layout: LayoutService;
    /** Routes local links to the plugins that handle them. */
    readonly Links: LinksService;
    /** Published commands, as the palette runs them. */
    readonly Commands: CommandsService;
    /** The theme and the user's appearance settings. */
    readonly Theme: ThemeService;
    /** The running app. */
    readonly App: AppService;
    /** The clipboard, the system browser and file manager, and the clock. */
    readonly System: SystemService;
    /** System notifications that follow the user's notification settings. */
    readonly Notifications: NotificationsService;
    /** Files in the workspace and the apps that open them. */
    readonly Workspace: WorkspaceService;
    /** Session changes for `ui.diffView` and read-only workspace change summaries. */
    readonly Diff: DiffService;
    /**
     * Terminal sessions on the server, for `ui.terminalSurface`.
     * @capability terminal
     */
    readonly Terminal: TerminalService;
    /**
     * Pages in this window's embedded browser, each a tab of a session's side region.
     * @capability embeds
     * @platform desktop
     */
    readonly Browser: BrowserService;
    /** The active session's or draft's composer. */
    readonly Composer: ComposerService;
    /**
     * Office documents laid out and drawn by the host, each on a thread of its own.
     * @platform desktop
     */
    readonly Office: OfficeService;
    /**
     * The app's own updates (Desktop's `Updater` IPC). The host checks, downloads and verifies on its own schedule; a plugin draws where it stands and asks for a check or the install.
     * @tier bundled
     * @platform desktop
     */
    readonly Updater: UpdaterService;
    /** Process and developer diagnostics. Perf and PerfControl are available on every build channel; they target a window half only. Memory and Metrics remain local/beta tools. Existing methods retain their individual availability. */
    readonly Diagnostics: DiagnosticsService;
    /**
     * Display sleep.
     * @capability power
     * @platform desktop
     */
    readonly Power: PowerService;
    /** QR codes. */
    readonly Qr: QrService;
    /** Images for `ui.image`: loaded from a source or handed over, decoded off the UI thread by the window's image cache (PNG and APNG, JPEG, GIF, WebP, BMP, ICO, AVIF, ICNS and SVG). */
    readonly Images: ImagesService;
    /**
     * Native hardware-accelerated video playback controllers for `ui.video`. Handles are released automatically when the plugin disposes or reloads.
     * @since 1.14
     */
    readonly Video: VideoService;
    /**
     * Bidirectional audio: clip and in-memory buffer playback, cross-platform system TTS, and supervised microphone capture.
     * @since 1.14
     */
    readonly Audio: AudioService;
    /** The plugin's own messages in the interface language, and numbers, dates and lists written the way the app writes them. A plugin's catalogs are `locales/<id>.json` in its folder: flat objects of message keys, the app's format. */
    readonly I18n: I18nService;
    /**
     * Client WebSocket connections off the UI thread.
     * @capability network
     * @since 1.14
     */
    readonly WebSocket: WebSocketService;
    /**
     * Server plugin inventory and package update administration.
     * @since 1.14
     */
    readonly Plugins: PluginsService;
    /**
     * Isolated live web surfaces owned by this plugin (parity with Desktop's `ctx.embeds.View`). Each embed runs in a private context with no access to user cookies, history, extensions or workspace files, and is closed automatically on plugin dispose or reload.
     * @capability embeds
     * @platform desktop
     * @since 1.14
     */
    readonly Embeds: EmbedsService;
    /**
     * Floating and auxiliary Rune windows contributed by this plugin through `ctx.AddWindow`.
     * @capability windows
     * @platform desktop
     * @since 1.14
     */
    readonly Windows: WindowsService;
    /**
     * Read-only session timeline turns, visible message anchor tracking, and programmatic scroll navigation.
     * @since 1.15
     */
    readonly Timeline: TimelineService;
    /**
     * Inline draft line comments unified with the host's code and diff comment store.
     * @since 1.15
     */
    readonly Comments: CommentsService;
    /**
     * Custom WGSL fragment shaders (desktop, requires the high-impact `shaders` capability) and zero-layer `ColorMatrix` filters (desktop and `wasm32`). Active window shaders and filters survive dormant VM sleep and are automatically reaped on reload, disable, or window close.
     * @since 1.22
     */
    readonly Shaders: ShadersService;
    /**
     * OS-backed encrypted secret storage (macOS Keychain, Windows Credential Manager, Linux Secret Service), namespaced per plugin (`opencode.plugin.<id>`) at the API boundary. Fail-closed: never falls back to plaintext files. Keys must match `[A-Za-z0-9._-]` (1..128 bytes, no leading `-`), and values are capped uniformly at 2560 bytes.
     * @capability secrets
     * @since 1.15
     */
    readonly Secrets: SecretsService;
}

/** What a plugin half's setup function receives. The window half's: see `plugin.defineWindow`. */
interface WindowContext<TOptions = Record<string, unknown>> {
    /** The plugin's id. */
    readonly id: string;
    /** Which half this is. */
    readonly half: Half;
    /** The contract version the host implements, such as `"1.0"`. */
    readonly contract: string;
    /**
     * Read-only user-configured options for this plugin from `opencode.json` or package configuration.
     * @since 1.20
     */
    readonly options: Readonly<TOptions>;
    /** A signal this plugin fires itself. */
    CreateSignal<T extends unknown[] = any[]>(): ScriptSignal<T>;
    /** A host-owned text field's content. The n-th editor a setup creates is the same field after a hot reload. */
    CreateEditor(initial?: string): Editor;
    /** Carries plain data across a hot reload: the host calls `save` on the old code and `load` on the new. */
    BindHotState<T = any>(save: () => T, load: (state: T) => void): void;
    /** Lazy host services map: destructure services (`const { Server, I18n } = ctx.services`) without eagerly initializing unused ones. The app half alone has: Askpass. */
    readonly services: WindowServices;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Sessions"): SessionsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Models"): ModelsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Server"): ServerService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Servers"): ServersService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Http"): HttpService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Process"): ProcessService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Store"): StoreService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Contracts"): ContractsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Console"): ConsoleService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Toast"): ToastService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Popover"): PopoverService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Dialog"): DialogService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Tabs"): TabsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Menu"): MenuService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Layout"): LayoutService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Links"): LinksService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Commands"): CommandsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Theme"): ThemeService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "App"): AppService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "System"): SystemService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Notifications"): NotificationsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Workspace"): WorkspaceService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Diff"): DiffService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Terminal"): TerminalService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Browser"): BrowserService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Composer"): ComposerService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Office"): OfficeService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Updater"): UpdaterService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Diagnostics"): DiagnosticsService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Power"): PowerService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Qr"): QrService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "Images"): ImagesService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Video"): VideoService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Audio"): AudioService;
    /** Returns a host service by name; each overload narrows the type. The app half alone has: Askpass. */
    GetService(name: "I18n"): I18nService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "WebSocket"): WebSocketService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Plugins"): PluginsService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Embeds"): EmbedsService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.14
     */
    GetService(name: "Windows"): WindowsService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.15
     */
    GetService(name: "Timeline"): TimelineService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.15
     */
    GetService(name: "Comments"): CommentsService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.22
     */
    GetService(name: "Shaders"): ShadersService;
    /**
     * Returns a host service by name; each overload narrows the type. The app half alone has: Askpass.
     * @since 1.15
     */
    GetService(name: "Secrets"): SecretsService;
    /** Adds a command to the palette, its keybind and its slash command. */
    AddCommand(spec: CommandSpec): Contribution;
    /** Adds a panel: tabs in the session's side region. */
    AddPanel(spec: PanelSpec): Contribution;
    /** Adds a row to Settings › Plugins. */
    AddSetting(spec: SettingSpec): Contribution;
    /** Adds a settings page, or a section on a host page. */
    AddSettingsPage(spec: SettingsPageSpec): Contribution;
    /** Adds an item to a host menu. */
    AddMenuItem(spec: MenuItemSpec): Contribution;
    /** Opens local links it matches. */
    AddLinkHandler(spec: LinkHandlerSpec): Contribution;
    /** Adds a pill at the titlebar's end. */
    AddTitlebarItem(spec: TitlebarItemSpec): Contribution;
    /** Adds a pill above the session composer. */
    AddComposerPill(spec: ComposerPillSpec): Contribution;
    /** Renders fenced code blocks of some languages. */
    AddCodeBlock(spec: CodeBlockSpec): Contribution;
    /** Adds a button beside code blocks' Copy button. */
    AddCodeBlockAction(spec: CodeBlockActionSpec): Contribution;
    /** Fills one of the shell's slots. */
    AddSlot<K extends SlotName>(spec: SlotSpec<K>): Contribution;
    /** Adds a color theme. */
    AddTheme(spec: ThemeSpec): Contribution;
    /** Shows files with some extensions. */
    AddFileViewer(spec: FileViewerSpec): Contribution;
    /**
     * Adds a source of servers. Add it in the app half so every window shares one list.
     * @capability servers
     */
    AddServerSource(spec: ServerSourceSpec): ServerSource;
    /** Adds a modal dialog, opened with `Dialog.Open`. */
    AddDialog<TData = Record<string, any>>(spec: DialogSpec<TData>): Contribution;
    /** Adds popover content, opened with `Popover.Open` or `ui.flyoutRow`. */
    AddPopover<TData = Record<string, any>>(spec: PopoverSpec<TData>): Contribution;
    /** Adds a tool to the app's client MCP server. */
    AddMcpTool<TArgs = Record<string, any>, TResult = any>(spec: McpToolSpec<TArgs, TResult>): Contribution;
    /**
     * Adds a floating or auxiliary Rune window, opened and managed through the `Windows` service.
     * @capability windows
     * @since 1.14
     */
    AddWindow(spec: WindowSpec): Contribution;
    /**
     * Adds a custom `@` mention provider to the composer.
     * @since 1.22
     */
    AddMentionProvider(spec: MentionProviderSpec): Contribution;
    /** Fires as the half goes away with the reason (`"quit"`, `"reload"`, `"disable"`, or `"window-close"`). Existing 0-argument listeners ignore the argument. The host disconnects every connection afterwards. */
    readonly Disposing: Signal<[DisposeReason]>;
    /** Fires as the window gains or loses focus. */
    readonly FocusChanged: Signal<[boolean]>;
}

/** Lazy host services available in the app half (`const { Server, I18n } = ctx.services`). The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
interface AppServices {
    /** The sessions the app holds. */
    readonly Sessions: SessionsService;
    /** The server's model catalog. */
    readonly Models: ModelsService;
    /** The OpenCode server this window works with: the server of the session or draft it shows, so a panel in a tab from another server talks to that server. A path that starts with `local:` goes to the app's own server. In the app half, the app's own server. */
    readonly Server: ServerService;
    /** The servers the app lists. */
    readonly Servers: ServersService;
    /**
     * HTTP requests off the UI thread.
     * @capability network
     */
    readonly Http: HttpService;
    /**
     * Child processes the host supervises.
     * @capability process
     * @platform desktop
     */
    readonly Process: ProcessService;
    /** Values the host saves for this plugin in the app's database. Both halves and every window share one copy. Every value is in memory before the plugin's setup runs, so a read never waits and has the saved value. A `Set` changes the value at once; it reaches the disk within 250 ms, and always when a window hides or closes and when the app quits. Names starting `rune.` are the host's own. */
    readonly Store: StoreService;
    /** Typed values plugins share. A plugin may provide only ids under its own id. */
    readonly Contracts: ContractsService;
    /** The plugin console. `console.log`, `console.info`, `console.debug`, `console.warn`, and `console.error` write here too. */
    readonly Console: ConsoleService;
    /** Short messages in a corner of the window. From the app half, in the focused window. */
    readonly Toast: ToastService;
    /** The theme and the user's appearance settings. */
    readonly Theme: ThemeService;
    /** The running app. */
    readonly App: AppService;
    /** The clipboard, the system browser and file manager, and the clock. */
    readonly System: SystemService;
    /** System notifications that follow the user's notification settings. */
    readonly Notifications: NotificationsService;
    /** Files in the workspace and the apps that open them. */
    readonly Workspace: WorkspaceService;
    /**
     * Terminal sessions on the server, for `ui.terminalSurface`.
     * @capability terminal
     */
    readonly Terminal: TerminalService;
    /**
     * The app's own updates (Desktop's `Updater` IPC). The host checks, downloads and verifies on its own schedule; a plugin draws where it stands and asks for a check or the install.
     * @tier bundled
     * @platform desktop
     */
    readonly Updater: UpdaterService;
    /** Process and developer diagnostics. Perf and PerfControl are available on every build channel; they target a window half only. Memory and Metrics remain local/beta tools. Existing methods retain their individual availability. */
    readonly Diagnostics: DiagnosticsService;
    /**
     * Display sleep.
     * @capability power
     * @platform desktop
     */
    readonly Power: PowerService;
    /** QR codes. */
    readonly Qr: QrService;
    /**
     * Credential prompts from child processes such as `ssh`.
     * @capability process
     * @platform desktop
     */
    readonly Askpass: AskpassService;
    /** The plugin's own messages in the interface language, and numbers, dates and lists written the way the app writes them. A plugin's catalogs are `locales/<id>.json` in its folder: flat objects of message keys, the app's format. */
    readonly I18n: I18nService;
    /**
     * Client WebSocket connections off the UI thread.
     * @capability network
     * @since 1.14
     */
    readonly WebSocket: WebSocketService;
    /**
     * Server plugin inventory and package update administration.
     * @since 1.14
     */
    readonly Plugins: PluginsService;
    /**
     * OS-backed encrypted secret storage (macOS Keychain, Windows Credential Manager, Linux Secret Service), namespaced per plugin (`opencode.plugin.<id>`) at the API boundary. Fail-closed: never falls back to plaintext files. Keys must match `[A-Za-z0-9._-]` (1..128 bytes, no leading `-`), and values are capped uniformly at 2560 bytes.
     * @capability secrets
     * @since 1.15
     */
    readonly Secrets: SecretsService;
}

/** What a plugin half's setup function receives. The app half's: see `plugin.defineApp`. */
interface AppContext<TOptions = Record<string, unknown>> {
    /** The plugin's id. */
    readonly id: string;
    /** Which half this is. */
    readonly half: Half;
    /** The contract version the host implements, such as `"1.0"`. */
    readonly contract: string;
    /**
     * Read-only user-configured options for this plugin from `opencode.json` or package configuration.
     * @since 1.20
     */
    readonly options: Readonly<TOptions>;
    /** A signal this plugin fires itself. */
    CreateSignal<T extends unknown[] = any[]>(): ScriptSignal<T>;
    /** Carries plain data across a hot reload: the host calls `save` on the old code and `load` on the new. */
    BindHotState<T = any>(save: () => T, load: (state: T) => void): void;
    /** Lazy host services map: destructure services (`const { Server, I18n } = ctx.services`) without eagerly initializing unused ones. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    readonly services: AppServices;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Sessions"): SessionsService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Models"): ModelsService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Server"): ServerService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Servers"): ServersService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Http"): HttpService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Process"): ProcessService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Store"): StoreService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Contracts"): ContractsService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Console"): ConsoleService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Toast"): ToastService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Theme"): ThemeService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "App"): AppService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "System"): SystemService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Notifications"): NotificationsService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Workspace"): WorkspaceService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Terminal"): TerminalService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Updater"): UpdaterService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Diagnostics"): DiagnosticsService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Power"): PowerService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Qr"): QrService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "Askpass"): AskpassService;
    /** Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders. */
    GetService(name: "I18n"): I18nService;
    /**
     * Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders.
     * @since 1.14
     */
    GetService(name: "WebSocket"): WebSocketService;
    /**
     * Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders.
     * @since 1.14
     */
    GetService(name: "Plugins"): PluginsService;
    /**
     * Returns a host service by name; each overload narrows the type. The window half alone has: Popover, Dialog, Tabs, Menu, Layout, Links, Commands, Diff, Browser, Composer, Office, Images, Video, Audio, Embeds, Windows, Timeline, Comments, Shaders.
     * @since 1.15
     */
    GetService(name: "Secrets"): SecretsService;
    /** Adds an item to the app menu bar. */
    AddMenubarItem(spec: MenubarItemSpec): Contribution;
    /**
     * Adds a source of servers. Add it in the app half so every window shares one list.
     * @capability servers
     */
    AddServerSource(spec: ServerSourceSpec): ServerSource;
    /** Adds a tool to the app's client MCP server. */
    AddMcpTool<TArgs = Record<string, any>, TResult = any>(spec: McpToolSpec<TArgs, TResult>): Contribution;
    /** Fires as the half goes away with the reason (`"quit"`, `"reload"`, `"disable"`, or `"window-close"`). Existing 0-argument listeners ignore the argument. The host disconnects every connection afterwards. */
    readonly Disposing: Signal<[DisposeReason]>;
}

// Modules -----------------------------------------------------------------------------------------

/** `require("@opencode/ui")`: declarative node constructors. Nodes build host elements directly; there is no virtual DOM. */
interface UiLibrary {
    /** A container with no direction of its own: children stack on top of each other. */
    box(props: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    box(style: UiBoxProps, props?: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A horizontal stack. */
    row(props: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    row(style: UiBoxProps, props?: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A vertical stack. */
    col(props: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    col(style: UiBoxProps, props?: UiBoxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A layout container whose border takes room in layout, snapped to device pixels at every display scale as a CSS `border-box` border does. */
    frame(props: UiFrameProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    frame(style: UiFrameProps, props?: UiFrameProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** Flexible space in a stack. */
    spacer(props?: UiSpacerProps): UiNode;
    /** A 1 px rule, laid out as a 1px CSS border is: one device pixel up to 1.5x, two at 2x. A box whose height counts its border holds it beside its content. */
    divider(props?: UiDividerProps): UiNode;
    /** Text. Values after the props fill `{1}`, `{2}`... in `content`, written straight into the text: `ui.text("{1} / {2}", VALUE, read, write)`. Other braces stay as they are. */
    text(content: string | number, props?: UiTextProps, ...args: (string | number)[]): UiNode;
    text(content: string | number, style: UiTextProps, props: UiTextProps, ...args: (string | number)[]): UiNode;
    /**
     * Inline rich text with styled spans, strikethroughs, and links (`onLink`).
     * @since 1.15
     */
    rich(items: UiRichItem[], props?: UiTextProps): UiNode;
    rich(items: UiRichItem[], style: UiTextProps, props?: UiTextProps): UiNode;
    /** One of the app's icons. */
    icon(name: IconName, props?: UiIconProps): UiNode;
    icon(name: IconName, style: UiIconProps, props: UiIconProps): UiNode;
    /** An image the host holds, or loads from `src`. While it loads its box shows the `placeholder`; `fallback` takes its place when it fails (a site's letter in place of its icon). */
    image(props: UiImageProps, fallback?: UiNode | (UiNode | string | number | null | undefined | false)[]): UiNode;
    image(style: UiImageProps, props: UiImageProps, fallback?: UiNode | (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A native video player bound to a `Video` handle or `src` (HTTP/HTTPS URL, server path, plugin file, or workspace file), with optional playback props, poster image, and native controls. */
    video(props: UiVideoProps): UiNode;
    /**
     * Wraps children with a custom WGSL fragment shader (desktop, requires `shaders`) and/or a `ColorMatrix` filter (desktop and `wasm32`).
     * @since 1.22
     */
    shader(props: UiShaderProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * A native GPU 2D vector canvas rendering declarative shapes (lines, polylines, polygons, rounded rects, circles/arcs, and SVG paths) with optional child overlay nodes and pointer/scroll callbacks.
     * @since 1.22
     */
    canvas(props: UiCanvasProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * An interactive GPU framebuffer/media surface rendering an `Images` handle (including live `Images.UpdateRgba` streams) with normalized pointer, scroll, and keyboard input callbacks.
     * @since 1.14
     */
    surface(props: UiSurfaceProps, fallback?: UiNode): UiNode;
    surface(style: UiSurfaceProps, props: UiSurfaceProps, fallback?: UiNode): UiNode;
    /** A number shown as text. Hosts that can animate changed digits do. */
    metric(props: UiMetricProps): UiNode;
    /** Text with the app's loading shimmer. */
    shimmer(content: string, props?: UiTextProps): UiNode;
    /** A keyboard shortcut chip. */
    keybind(props: UiKeybindProps): UiNode;
    /** The app's own button. */
    button(props: UiButtonProps): UiNode;
    /** The app's own icon button. */
    iconButton(props: UiIconButtonProps): UiNode;
    /** The app's own switch. */
    switch(props: UiSwitchProps): UiNode;
    /**
     * Desktop's compact checkbox with its label.
     * @since 1.7
     */
    checkbox(props: UiCheckboxProps): UiNode;
    /** A radio row. */
    radio(props: UiRadioProps): UiNode;
    /** The app's own text field. */
    field(props: UiFieldProps): UiNode;
    /**
     * A listbox container (`role="listbox"`) of selectable `ui.option` rows.
     * @since 1.12
     */
    listbox(props?: UiListboxProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * One selectable option row (`role="option"`) inside a `ui.listbox`.
     * @since 1.12
     */
    option(props?: UiOptionProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * Desktop's select dropdown control.
     * @since 1.12
     */
    select(props: UiSelectProps): UiNode;
    /** The app's segmented control. */
    segmented(props: UiSegmentedProps): UiNode;
    /** The app's spinner. */
    loader(props?: UiLoaderProps): UiNode;
    /** The app's progress ring: a track and an arc from twelve o'clock, clockwise. */
    progressCircle(props: UiProgressCircleProps): UiNode;
    /**
     * A themed linear progress track with optional 30 fps indeterminate sweep.
     * @since 1.22
     */
    progressBar(props: UiProgressBarProps): UiNode;
    /**
     * A pill or underline tab bar with labels, optional icons, and badges.
     * @since 1.22
     */
    tabs(props: UiTabsProps): UiNode;
    /**
     * An expandable disclosure section wrapping `rune_kit::Collapsible`.
     * @since 1.22
     */
    collapsible(props: UiCollapsibleProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * A range slider wrapping `rune_kit::Slider` with optional numeric readout.
     * @since 1.22
     */
    slider(props: UiSliderProps): UiNode;
    /**
     * A structured data table with optional sticky header, sorting, and row selection.
     * @since 1.22
     */
    table(props: UiTableProps): UiNode;
    /**
     * A controlled hierarchical tree view for custom outlines and structured items.
     * @since 1.22
     */
    tree(props: UiTreeProps): UiNode;
    /**
     * A line, bar, or compact sparkline chart backed by `rune-kit`.
     * @since 1.22
     */
    chart(props: UiChartProps): UiNode;
    /** A server's health indicator, for a server source's row. */
    serverIndicator(props: UiServerIndicatorProps): UiNode;
    /** A status capsule. */
    pill(props: UiPillProps): UiNode;
    /**
     * Desktop's compact badge.
     * @since 1.11
     */
    badge(props: UiBadgeProps): UiNode;
    /** A settings row: title and description beside a control. */
    settingsRow(props: UiSettingsRowProps, control?: UiNode): UiNode;
    /** A card of settings rows. */
    settingsList(props: UiSettingsListProps, rows: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A popover row that opens a nested popover. */
    flyoutRow(props: UiFlyoutRowProps): UiNode;
    /** The app's dialog header: title, description and close button. Its close button closes this plugin's dialog, as Esc does. */
    dialogHeader(props: UiDialogHeaderProps): UiNode;
    /**
     * Wraps `children[0]` (trigger) and shows rich `UiNode` `children[1]` in a floating tooltip surface while hovered or while `open` is true.
     * @since 1.14
     */
    tooltip(props: UiTooltipProps, children: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * Wraps children as a draggable item matched to `ui.dropZone` targets in the same `group`.
     * @since 1.15
     */
    dragItem(props: UiDragItemProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * Drop target accepting items from `ui.dragItem` sources in the same `group`, with before/inside/after placement.
     * @since 1.15
     */
    dropZone(props: UiDropZoneProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * Two panes separated by a pointer- and keyboard-resizable divider.
     * @since 1.15
     */
    splitPane(props: UiSplitPaneProps, children: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /**
     * An inline syntax-highlighted code snippet without requiring a workspace file. Native: the host renders it.
     * @since 1.15
     */
    code(props: UiCodeProps): UiNode;
    /** Markdown, as the timeline draws a reply. Native: the host renders it. */
    markdown(props: UiMarkdownProps): UiNode;
    /** A long list that builds only its visible rows. Native: the host renders it. */
    virtualList(props: UiVirtualListProps): UiNode;
    /** A terminal. Native: the host renders it. */
    terminalSurface(props: UiTerminalSurfaceProps): UiNode;
    /** A terminal tab's label: its prompt glyph and title, at most 160 wide. Native: the host renders it. */
    terminalTabLabel(props: UiTerminalTabLabelProps): UiNode;
    /** A web page. Native: the host renders it. */
    browserSurface(props: UiBrowserSurfaceProps): UiNode;
    /** A highlighted file. Native: the host renders it. */
    codeView(props: UiCodeViewProps): UiNode;
    /** Changes, split or unified. Native: the host renders it. */
    diffView(props: UiDiffViewProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** A folder's file tree. Native: the host renders it. */
    fileTree(props: UiFileTreeProps): UiNode;
    /** A resizable sidebar at a panel's start or end, its children stacked in it. Native: the host renders it. */
    panelSidebar(props: UiPanelSidebarProps, children?: (UiNode | string | number | null | undefined | false)[]): UiNode;
    /** The app's Open in split button for a path. Native: the host renders it. */
    openInButton(props: UiOpenInButtonProps): UiNode;
    /** A Word document's pages or a deck's slides, fit to the pane's width, with zoom controls. Native: the host renders it. */
    officePages(props: UiOfficePagesProps): UiNode;
    /** A workbook's sheet: its headers and the cells under the scroll position. Native: the host renders it. */
    officeSheet(props: UiOfficeSheetProps): UiNode;
    /** An interactive UI outline, from a ```` ```ui ```` code block. Native: the host renders it. */
    genUi(props: UiGenUiProps): UiNode;
    /**
     * An isolated embedded web surface created by `Embeds.CreateAsync`, usable in panels, dialogs, slots and auxiliary windows. Native: the host renders it.
     * @since 1.14
     */
    embed(props: UiEmbedProps): UiNode;
    /**
     * A GPU vector performance chart painted directly from the current window's published snapshot without JS RGBA buffers or image atlas uploads. Native: the host renders it.
     * @since 1.19
     */
    perfChart(props: UiPerfChartProps): UiNode;
    /** A literal color from `#RRGGBB` or `#RRGGBBAA`. Prefer a semantic token, which follows the theme. */
    hex(color: string): HexColor;
    /** A node for each item, as children to pass on: `build(item, index)`, memoized per item as `view.Memo` is, by its key and version. A render builds again only the items whose version changed. `key` and `version` are field names (`"id"`) or functions of the item. An item's key becomes its node's key, so keep keys unique in the render. Put everything the row draws with, the theme among it, in its version. */
    each<T>(items: T[], key: string | ((item: T, index: number) => string | number), version: string | ((item: T, index: number) => MemoVersion), build: (item: T, index: number) => UiNode): UiNode[];
    /** JSX element factory (`__rune_jsx`): creates a UI node or invokes a function component. */
    h: typeof __rune_jsx;
    /** JSX Fragment sentinel (`__rune_frag`, used by `<>...</>`). */
    readonly Fragment: typeof __rune_frag;
}

/** `require("@opencode/plugin")`: defines a plugin's halves. */
interface PluginLibrary {
    /** The contract version the host implements, such as `"1.0"`. */
    readonly contract: string;
    /** Defines the window half: `setup` runs once per window. Export the result from `init.js` (`module.exports = plugin.defineWindow(...)`). */
    defineWindow<TOptions = Record<string, unknown>>(setup: (ctx: WindowContext<TOptions>) => void): PluginHalf;
    /** Defines the app half: `setup` runs once per process, before any window half. Export the result from `app.js` (`module.exports = plugin.defineApp(...)`). */
    defineApp<TOptions = Record<string, unknown>>(setup: (ctx: AppContext<TOptions>) => void): PluginHalf;
}

/** `require("@rune/signal")`: creates plugin-owned script signals. */
interface RuneSignalLibrary {
    /** Creates a new plugin-owned script signal. */
    "new"<T extends unknown[] = any[]>(): ScriptSignal<T>;
}

// Globals and ambient modules ---------------------------------------------------------------------

/** Cooperative scheduling on the host's frame clock. Waiting costs no CPU. */
interface TaskLibrary {
    /** Per-VM disposal signal, aborted automatically on hot reload or plugin teardown. */
    readonly signal: AbortSignal;
    /** Runs a function now (catching synchronous and Promise errors). */
    spawn<A extends unknown[], R = unknown>(callback: (...args: A) => R, ...args: A): TaskHandle;
    /** Runs a function at the end of the current handler or event batch, before the frame commits. */
    defer<A extends unknown[], R = unknown>(callback: (...args: A) => R, ...args: A): TaskHandle;
    /** Runs a function after `seconds`. */
    delay<A extends unknown[], R = unknown>(seconds: number, callback: (...args: A) => R, ...args: A): TaskHandle;
    /** Resolves after `seconds`, or on the next frame without it. Returns the seconds that passed. Not allowed in a render. Async: returns a Promise (call with `await` from an async handler, task or signal callback). */
    wait(seconds?: number): Promise<number>;
    /** Cancels a scheduled or waiting task and its pending request. */
    cancel(handle: TaskHandle): void;
}

/** Cooperative scheduling on the host's frame clock. Waiting costs no CPU. */
declare const task: TaskLibrary;

/** Host console logging for plugin scripts. */
declare const console: {
    log(...args: any[]): void;
    info(...args: any[]): void;
    warn(...args: any[]): void;
    error(...args: any[]): void;
    debug(...args: any[]): void;
};

/** Schedules `callback` after `ms` milliseconds on the host frame clock and returns a timer id. */
declare function setTimeout<A extends unknown[] = []>(callback: (...args: A) => unknown, ms?: number, ...args: A): number;
/** Cancels a timer scheduled by `setTimeout` (or `setInterval`). */
declare function clearTimeout(id?: number | null): void;
/** Schedules `callback` repeatedly every `ms` milliseconds on the host frame clock and returns a timer id. */
declare function setInterval<A extends unknown[] = []>(callback: (...args: A) => unknown, ms?: number, ...args: A): number;
/** Cancels a repeating timer scheduled by `setInterval` (or `setTimeout`). */
declare function clearInterval(id?: number | null): void;

/** Event delivered to `AbortSignal` listeners when aborted. */
interface AbortEvent {
    readonly type: "abort";
    readonly target: AbortSignal;
    readonly currentTarget: AbortSignal;
}

type AbortListener =
    | ((this: AbortSignal, event: AbortEvent) => unknown)
    | { handleEvent(event: AbortEvent): unknown };

/** Standard cancellation signal provided by `AbortController`, `AbortSignal.*`, and `task.signal`. */
interface AbortSignal {
    readonly aborted: boolean;
    readonly reason: any;
    onabort: ((this: AbortSignal, event: AbortEvent) => unknown) | null;
    addEventListener(type: "abort", listener: AbortListener, options?: { once?: boolean }): void;
    removeEventListener(type: "abort", listener: AbortListener): void;
    throwIfAborted(): void;
}

declare var AbortSignal: {
    readonly prototype: AbortSignal;
    new (): never;
    abort(reason?: any): AbortSignal;
    timeout(milliseconds: number): AbortSignal;
    any(signals: Iterable<AbortSignal>): AbortSignal;
};

/** Standard controller whose `abort(reason?)` triggers its paired `AbortSignal`. */
interface AbortController {
    readonly signal: AbortSignal;
    abort(reason?: any): void;
}

declare var AbortController: {
    readonly prototype: AbortController;
    new (): AbortController;
};

/** JSX Fragment sentinel (`<>...</>`). */
declare const __rune_frag: unique symbol;
/** JSX element factory lowered automatically from `.tsx` and `.jsx` files. */
declare function __rune_jsx(
    tag: string | typeof __rune_frag | ((props: any) => any),
    props?: Record<string, any> | null,
    ...children: any[]
): UiNode;

/** Ambient JSX type definitions for zero-build `.tsx` and `.jsx` PsychoScript plugins. */
declare namespace JSX {
    type Element = UiNode;
    type ElementType =
        | keyof IntrinsicElements
        | ((props: any) => UiNode | UiNode[] | string | number | boolean | null | undefined);
    interface IntrinsicAttributes {
        key?: string | number;
    }
    interface ElementChildrenAttribute {
        children: {};
    }
    type TextChild = string | number | boolean | null | undefined | TextChild[];
    type RichChild = UiRichItem | boolean | null | undefined | RichChild[];
    type Child = UiNode | string | number | boolean | null | undefined | Child[];
    interface IntrinsicElements {
        box: UiBoxProps & { children?: Child };
        row: UiBoxProps & { children?: Child };
        col: UiBoxProps & { children?: Child };
        frame: UiFrameProps & { children?: Child };
        spacer: UiSpacerProps;
        divider: UiDividerProps;
        text: UiTextProps & { children?: TextChild };
        rich: UiTextProps & { children?: RichChild };
        icon: UiIconProps & { children: IconName };
        image: UiImageProps & { children?: Child };
        video: UiVideoProps;
        shader: UiShaderProps & { children?: Child };
        canvas: UiCanvasProps & { children?: Child };
        surface: UiSurfaceProps & { children?: Child };
        metric: UiMetricProps;
        shimmer: UiTextProps & { children?: TextChild };
        keybind: UiKeybindProps;
        button: UiButtonProps;
        iconButton: UiIconButtonProps;
        switch: UiSwitchProps;
        checkbox: UiCheckboxProps;
        radio: UiRadioProps;
        field: UiFieldProps;
        listbox: UiListboxProps & { children?: Child };
        option: UiOptionProps & { children?: Child };
        select: UiSelectProps;
        segmented: UiSegmentedProps;
        loader: UiLoaderProps;
        progressCircle: UiProgressCircleProps;
        progressBar: UiProgressBarProps;
        tabs: UiTabsProps;
        collapsible: UiCollapsibleProps & { children?: Child };
        slider: UiSliderProps;
        table: UiTableProps;
        tree: UiTreeProps;
        chart: UiChartProps;
        serverIndicator: UiServerIndicatorProps;
        pill: UiPillProps;
        badge: UiBadgeProps;
        settingsRow: UiSettingsRowProps & { children?: Child };
        settingsList: UiSettingsListProps & { children?: Child };
        flyoutRow: UiFlyoutRowProps;
        dialogHeader: UiDialogHeaderProps;
        tooltip: UiTooltipProps & { children?: Child };
        dragItem: UiDragItemProps & { children?: Child };
        dropZone: UiDropZoneProps & { children?: Child };
        splitPane: UiSplitPaneProps & { children?: Child };
        code: Omit<UiCodeProps, "content"> & { content?: string; children?: TextChild };
        markdown: UiMarkdownProps;
        virtualList: UiVirtualListProps;
        terminalSurface: UiTerminalSurfaceProps;
        terminalTabLabel: UiTerminalTabLabelProps;
        browserSurface: UiBrowserSurfaceProps;
        codeView: UiCodeViewProps;
        diffView: UiDiffViewProps & { children?: Child };
        fileTree: UiFileTreeProps;
        panelSidebar: UiPanelSidebarProps & { children?: Child };
        openInButton: UiOpenInButtonProps;
        officePages: UiOfficePagesProps;
        officeSheet: UiOfficeSheetProps;
        genUi: UiGenUiProps;
        embed: UiEmbedProps;
        perfChart: UiPerfChartProps;
    }
}

/** CommonJS module object for plugin entrypoints and local modules. */
declare var module: { exports: any };
declare var exports: any;

/** Loads a built-in host module (`@opencode/*`, `@rune/*`) or a local plugin module (`@self/*`, `./...`). */
declare function require(id: "@opencode/plugin"): PluginLibrary;
declare function require(id: "@opencode/ui"): UiLibrary;
declare function require(id: "@rune/ui"): UiLibrary;
declare function require(id: "@rune/signal"): RuneSignalLibrary;
declare function require(id: string): any;

declare module "@opencode/plugin" {
    const plugin: PluginLibrary;
    export = plugin;
}

declare module "@opencode/ui" {
    namespace ui {
        type Token = SemanticToken;
        type Color = SemanticToken | HexColor;
        type Size = UiSize;
        type Node = UiNode;
        type Handler = UiHandler;
        type Event = UiEvent;
        type LayoutProps = UiLayoutProps;
        type Pin = UiPin;
        type Point = UiPoint;
        type RichSegment = UiRichSegment;
        type RichItem = UiRichItem;
        type BoxProps = UiBoxProps;
        type FrameProps = UiFrameProps;
        type TextProps = UiTextProps;
        type SpacerProps = UiSpacerProps;
        type DividerProps = UiDividerProps;
        type IconProps = UiIconProps;
        type ImageProps = UiImageProps;
        type VideoProps = UiVideoProps;
        type ShaderProps = UiShaderProps;
        type CanvasProps = UiCanvasProps;
        type SurfaceProps = UiSurfaceProps;
        type MetricProps = UiMetricProps;
        type ButtonProps = UiButtonProps;
        type IconButtonProps = UiIconButtonProps;
        type SwitchProps = UiSwitchProps;
        type CheckboxProps = UiCheckboxProps;
        type RadioProps = UiRadioProps;
        type FieldProps = UiFieldProps;
        type SegmentedItem = UiSegmentedItem;
        type ListboxProps = UiListboxProps;
        type OptionProps = UiOptionProps;
        type SelectOption = UiSelectOption;
        type SelectProps = UiSelectProps;
        type SegmentedProps = UiSegmentedProps;
        type LoaderProps = UiLoaderProps;
        type ServerIndicatorProps = UiServerIndicatorProps;
        type PillProps = UiPillProps;
        type KeybindProps = UiKeybindProps;
        type SettingsRowProps = UiSettingsRowProps;
        type SettingsListProps = UiSettingsListProps;
        type FlyoutRowProps = UiFlyoutRowProps;
        type BadgeProps = UiBadgeProps;
        type ProgressBarProps = UiProgressBarProps;
        type TabItem = UiTabItem;
        type TabsProps = UiTabsProps;
        type CollapsibleProps = UiCollapsibleProps;
        type SliderProps = UiSliderProps;
        type TableColumn = UiTableColumn;
        type TableProps = UiTableProps;
        type TreeProps = UiTreeProps;
        type ChartSeries = UiChartSeries;
        type ChartProps = UiChartProps;
        type DialogHeaderProps = UiDialogHeaderProps;
        type TooltipProps = UiTooltipProps;
        type DragItemProps = UiDragItemProps;
        type DropZoneProps = UiDropZoneProps;
        type SplitPaneProps = UiSplitPaneProps;
        type CodeProps = UiCodeProps;
        type MarkdownProps = UiMarkdownProps;
        type VirtualListProps = UiVirtualListProps;
        type TerminalSurfaceProps = UiTerminalSurfaceProps;
        type TerminalTabLabelProps = UiTerminalTabLabelProps;
        type BrowserSurfaceProps = UiBrowserSurfaceProps;
        type CodeViewProps = UiCodeViewProps;
        type DiffViewProps = UiDiffViewProps;
        type FileTreeProps = UiFileTreeProps;
        type PanelSidebarProps = UiPanelSidebarProps;
        type OpenInButtonProps = UiOpenInButtonProps;
        type OfficePagesProps = UiOfficePagesProps;
        type OfficeSheetProps = UiOfficeSheetProps;
        type GenUiProps = UiGenUiProps;
        type ProgressCircleProps = UiProgressCircleProps;
        type EmbedProps = UiEmbedProps;
        type PerfChartProps = UiPerfChartProps;
        type Align = UiAlign;
        type Justify = UiJustify;
        type Direction = UiDirection;
        type EventKind = UiEventKind;
    }
    const ui: UiLibrary;
    export = ui;
}

declare module "@rune/ui" {
    namespace ui {
        type Token = SemanticToken;
        type Color = SemanticToken | HexColor;
        type Size = UiSize;
        type Node = UiNode;
        type Handler = UiHandler;
        type Event = UiEvent;
        type LayoutProps = UiLayoutProps;
        type Pin = UiPin;
        type Point = UiPoint;
        type RichSegment = UiRichSegment;
        type RichItem = UiRichItem;
        type BoxProps = UiBoxProps;
        type FrameProps = UiFrameProps;
        type TextProps = UiTextProps;
        type SpacerProps = UiSpacerProps;
        type DividerProps = UiDividerProps;
        type IconProps = UiIconProps;
        type ImageProps = UiImageProps;
        type VideoProps = UiVideoProps;
        type ShaderProps = UiShaderProps;
        type CanvasProps = UiCanvasProps;
        type SurfaceProps = UiSurfaceProps;
        type MetricProps = UiMetricProps;
        type ButtonProps = UiButtonProps;
        type IconButtonProps = UiIconButtonProps;
        type SwitchProps = UiSwitchProps;
        type CheckboxProps = UiCheckboxProps;
        type RadioProps = UiRadioProps;
        type FieldProps = UiFieldProps;
        type SegmentedItem = UiSegmentedItem;
        type ListboxProps = UiListboxProps;
        type OptionProps = UiOptionProps;
        type SelectOption = UiSelectOption;
        type SelectProps = UiSelectProps;
        type SegmentedProps = UiSegmentedProps;
        type LoaderProps = UiLoaderProps;
        type ServerIndicatorProps = UiServerIndicatorProps;
        type PillProps = UiPillProps;
        type KeybindProps = UiKeybindProps;
        type SettingsRowProps = UiSettingsRowProps;
        type SettingsListProps = UiSettingsListProps;
        type FlyoutRowProps = UiFlyoutRowProps;
        type BadgeProps = UiBadgeProps;
        type ProgressBarProps = UiProgressBarProps;
        type TabItem = UiTabItem;
        type TabsProps = UiTabsProps;
        type CollapsibleProps = UiCollapsibleProps;
        type SliderProps = UiSliderProps;
        type TableColumn = UiTableColumn;
        type TableProps = UiTableProps;
        type TreeProps = UiTreeProps;
        type ChartSeries = UiChartSeries;
        type ChartProps = UiChartProps;
        type DialogHeaderProps = UiDialogHeaderProps;
        type TooltipProps = UiTooltipProps;
        type DragItemProps = UiDragItemProps;
        type DropZoneProps = UiDropZoneProps;
        type SplitPaneProps = UiSplitPaneProps;
        type CodeProps = UiCodeProps;
        type MarkdownProps = UiMarkdownProps;
        type VirtualListProps = UiVirtualListProps;
        type TerminalSurfaceProps = UiTerminalSurfaceProps;
        type TerminalTabLabelProps = UiTerminalTabLabelProps;
        type BrowserSurfaceProps = UiBrowserSurfaceProps;
        type CodeViewProps = UiCodeViewProps;
        type DiffViewProps = UiDiffViewProps;
        type FileTreeProps = UiFileTreeProps;
        type PanelSidebarProps = UiPanelSidebarProps;
        type OpenInButtonProps = UiOpenInButtonProps;
        type OfficePagesProps = UiOfficePagesProps;
        type OfficeSheetProps = UiOfficeSheetProps;
        type GenUiProps = UiGenUiProps;
        type ProgressCircleProps = UiProgressCircleProps;
        type EmbedProps = UiEmbedProps;
        type PerfChartProps = UiPerfChartProps;
        type Align = UiAlign;
        type Justify = UiJustify;
        type Direction = UiDirection;
        type EventKind = UiEventKind;
    }
    const ui: UiLibrary;
    export = ui;
}

declare module "@rune/signal" {
    const signal: RuneSignalLibrary;
    export = signal;
}

declare module "@self/*" {
    const mod: any;
    export = mod;
}
