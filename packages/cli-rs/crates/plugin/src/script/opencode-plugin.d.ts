// OpenCode plugin contract 2.0: the types of a script plugin, as the module `opencode:plugin`.
// Generated from crates/plugin-abi/schema/v2.json by `bun run generate` (script/gen/plugin-types-ts.ts). Do not edit.
//
// The host registers the real module; this file only types it for `tsc` and editors. Place it beside your plugin
// (or run `opencode-native plugin types <dir>`) and check with `opencode-native plugin check <dir>`.
//
// Handlers that act may be `async`: `await host.confirm({ ... })` and `await host.fetch({ ... })` wait in a
// straight line, and the plugin goes on with other calls meanwhile. A failed wait rejects with an `Error` named
// `HostError`, or `AbortError` when its mount closed first. A task keeps the owner of the handler that started it:
// what it asks for after a wait is still that mount's, or the activation's. `sleep` and `every` keep time on the
// host's clock, with no thread.

declare module "opencode:plugin" {
  // The contract's definitions --------------------------------------------------------------------------------------

  /** Where an absolute node sits: cells from its parent's edges, and its paint order. */
  export type Absolute = {
    top?: number | null
    right?: number | null
    bottom?: number | null
    left?: number | null
    z?: number
  }

  /** What a click asks the host to do. */
  export type Action = {
    name: string
    input?: string | null
    type: "command"
  }

  /** A notice. */
  export type Alert = {
    title: string
    message: string
    action?: Action | null
    size?: PanelSize | null
    centered?: boolean
  }

  export type Align = "stretch" | "start" | "center" | "end"

  /** One of a named group of a scroll's anchors. */
  export type Anchor = {
    group: string
    variant?: string
  }

  /** An anchor and its row in its scroll's content. */
  export type AnchorAt = {
    id: string
    owner: string
    row: number
    index?: number
    variant?: string
  }

  /** A notification and a sound. */
  export type Attention = {
    message: string
    title?: string | null
    notify?: When | null
    sound?: Sound | null
  }

  /** One key of a layer. */
  export type Bind = {
    key: string
    name: string
    title?: string | null
    hold?: boolean
    command?: string | null
  }

  /** A border on a box's edge. */
  export type Border = {
    sides?: Sides
    style?: BorderStyle
    color?: Color | null
    title?: string | null
    title_align?: TitleAlign
    bottom_title?: string | null
    bottom_title_align?: TitleAlign
  }

  export type BorderStyle = "single" | "double" | "rounded" | "heavy"

  export type Button = "left" | "middle" | "right"

  /** What changed since a render's or a surface's last view. */
  export type Changed = {
    all?: boolean
    sessions?: string[]
    lists?: string[]
    messages?: Array<[string, string]>
    locations?: LocationRef[]
    local?: boolean
    size?: boolean
    woken?: boolean
  }

  /** What a click on a node runs. */
  export type Click = {
    action: Action
    on: Press
  }

  /** A theme token path (`text.muted`), a scale step (`interactive.500`), `#rrggbb`, or an Rgba. */
  export type Color = Rgba | string

  /** The composer on screen. */
  export type Composer = {
    text: string
    cursor: number
    focused: boolean
  }

  /** An edit of the composer. */
  export type ComposerEdit = {
    text: string
    type: "set"
  } | {
    text: string
    type: "insert"
  } | {
    type: "submit"
  }

  /** A question with two answers. */
  export type Confirm = {
    title: string
    message: string
    action: Action
    label?: ConfirmLabel
    size?: PanelSize | null
    centered?: boolean
  }

  /** The labels of a confirm's answers. */
  export type ConfirmLabel = {
    confirm?: string | null
    cancel?: string | null
  }

  /** Content a view gave the host (`View::content`). */
  export type ContentRef = number

  /** A dialog the host shows. */
  export type Dialog = {
    title: string
    action: Action
    placeholder?: string | null
    value?: string | null
    description?: string | null
    type: "prompt"
  } | {
    key: string
    type: "close"
  } | {
    dialog: Dialog
    dismissed: Action
    type: "dismissable"
  } | Panel & {
    type: "panel"
  } | Select & {
    type: "select"
  } | Confirm & {
    type: "confirm"
  } | Alert & {
    type: "alert"
  } | ErrorDetails & {
    type: "error-details"
  } | Images & {
    type: "images"
  } | DialogSurface & {
    type: "surface"
  }

  /** A dialog whose body is a new mount of the plugin's dialog surface. */
  export type DialogSurface = {
    surface: string
    key?: string | null
    size?: PanelSize | null
    centered?: boolean
    title?: string | null
  }

  export type DiffView = "unified" | "split"

  /** Where a dropped drag started. */
  export type Dragged = {
    surface: string
    node: string
  }

  export type Edge = "top" | "bottom"

  /** Cells at each edge. */
  export type Edges = {
    top?: number
    right?: number
    bottom?: number
    left?: number
  }

  /** The host's view of an error. */
  export type ErrorDetails = {
    title: string
    error: string
    source?: string | null
    context?: string | null
    back?: Action | null
    reference?: string | null
    key?: string | null
    plugin?: string | null
  }

  /** A session's family: its subagent sessions. */
  export type Family = {
    members: Member[]
    cost: number
    shells?: number
    scripts?: number
    images?: number
    videos?: number
  }

  /** A Markdown code fence. */
  export type Fence = {
    language: string
    info: string
    code: string
    streaming: boolean
    closed: boolean
    key: number
    width?: number
  }

  /** What a `render-fence` request answers. */
  export type Fenced = {
    type: "code"
  } | {
    type: "keep"
  } | {
    lines: Line[]
    fg?: Color | null
    drag?: boolean
    type: "lines"
  }

  /** A request of the HTTP API, which a `reply` request answers. */
  export type Fetch = {
    method: string
    path: string
    query?: Array<[string, string]>
    body?: unknown
    bytes?: boolean
  }

  export type Fit = "contain" | "cover" | "fill"

  /** Where the focus is, for the call's mount. */
  export type Focused = {
    surface: boolean
    node?: string | null
  }

  /** A program the host runs in the foreground. */
  export type Foreground = {
    command: string
    args?: string[]
    cwd?: string | null
  }

  /** What a row shows before its title. */
  export type Gutter = "spinner" | {
    span: Span
  }

  export type Handled = "consume" | "pass"

  /** An image, in base64. */
  export type Image = {
    data: string
    name?: string | null
  }

  /** Images to look through. */
  export type Images = {
    images: Image[]
    index?: number
  }

  /** The host's version, size and location. */
  export type Info = {
    version: string
    size: [number, number]
    location: LocationRef
    failed_plugins?: number
    locale?: string | null
  }

  /** An event the host routes to a handler. */
  export type InputEvent = {
    text: string
    type: "paste"
  } | {
    node: string
    inside: boolean
    type: "hover"
  } | {
    surface: string
    type: "closed"
  } | {
    event: ScrollEvent
    type: "scroll"
  } | {
    node: string
    text: string
    seq?: number
    type: "change"
  } | {
    node: string
    text: string
    type: "submit"
  } | {
    mount: MountId
    mounted: boolean
    slot?: SlotInput | null
    type: "mount"
  } | Key & {
    type: "key"
  } | Pointer & {
    type: "pointer"
  }

  export type Justify = "start" | "end" | "center" | "space-between" | "space-around"

  /** A key. */
  export type Key = {
    key: string
    bind?: string | null
    text?: string | null
  }

  /** A key of a sequence in progress. */
  export type KeymapPending = {
    key: string
    token?: string | null
  }

  /** Keys a plugin takes while its scope holds. */
  export type Layer = {
    scope: LayerScope
    priority?: number
    mode?: string | null
    keys?: Bind[]
    any?: boolean
    paste?: boolean
  }

  /** Where a layer holds. */
  export type LayerScope = "surface" | "composer" | "global" | {
    node: string
  }

  /** How a node takes space in its parent's row or column. */
  export type Layout = {
    width?: Width | null
    grow?: boolean
    shrink?: boolean | null
    min_width?: Width | null
    max_width?: Width | null
    height?: Width | null
    min_height?: Width | null
    max_height?: Width | null
    margin?: Edges | null
    absolute?: Absolute | null
  }

  /** A line of styled text. */
  export type Line = Span[]

  /** An item of a list: a node with an id, and the rows assumed until it is laid out. */
  export type ListItem = {
    node: Node
    estimate?: number
  }

  /** A location: a directory, and a workspace in it. */
  export type LocationRef = {
    directory: string
    workspace?: string | null
  }

  /** A text as the host's text layout counts it: its cells in a row, and its graphemes. */
  export type Measure = {
    cells: number
    graphemes: number
  }

  /** A session of a family. */
  export type Member = {
    id: string
    status: SessionStatus
    updated: number
    parent?: string | null
    jobs?: number
  }

  export type Mode = "dark" | "light"

  /** One mount of a surface; a new generation each time. */
  export type MountId = {
    surface: string
    key: string
    generation: number
  }

  /** A node of a surface's tree. */
  export type Node = {
    id?: string | null
    row?: boolean
    gap?: number
    padding?: [number, number]
    justify?: Justify
    align?: Align
    bg?: Color | null
    layout?: Layout
    on_click?: Click | null
    children?: Node[]
    border?: Border | null
    padding_sides?: Edges | null
    wrap?: boolean
    overflow?: Overflow
    sticky?: Edge | null
    anchor?: Anchor | null
    split?: Split | null
    type: "box"
    visible?: boolean
    focusable?: boolean
    pointer?: boolean
    hover?: Color | null
    hover_events?: boolean
  } | {
    spans: Span[]
    id?: string | null
    fg?: Color | null
    wrap?: Wrap
    truncate?: boolean
    selectable?: boolean
    hover_fg?: Color | null
    layout?: Layout
    on_click?: Click | null
    hover_events?: boolean
    type: "text"
  } | {
    path: string
    type: "slot"
  } | {
    source: Source
    id?: string | null
    type: "markdown"
  } | {
    label: string
    id?: string | null
    type: "spinner"
  } | {
    id?: string | null
    height?: number | null
    follow?: boolean
    layout?: Layout
    children?: Node[]
    notify_top?: string | null
    user_scroll?: boolean
    scrollbar?: boolean
    type: "scroll"
  } | {
    content: Source
    id?: string | null
    view?: DiffView
    filetype?: string | null
    hunks?: string | null
    wrap?: Wrap
    padding?: number
    type: "diff"
  } | {
    id?: string | null
    value?: string
    placeholder?: string
    lines?: number | null
    layout?: Layout
    seen?: number | null
    type: "input"
  } | {
    id?: string | null
    row?: boolean
    items?: ListItem[]
    layout?: Layout
    notify_top?: string | null
    user_scroll?: boolean
    type: "list"
  } | {
    content: Source
    id?: string | null
    filetype?: string | null
    numbers?: boolean
    layout?: Layout
    type: "code"
  } | {
    content: Source
    id?: string | null
    fit?: Fit
    layout?: Layout
    type: "image"
  } | {
    key: string
    type: "keep"
  } | {
    id?: string | null
    layout?: Layout
    version?: number
    animate?: boolean
    type: "canvas"
  } | {
    id?: string | null
    bg?: Color | null
    layout?: Layout
    type: "fence"
  }

  /** A node's place on the screen. */
  export type NodeRect = {
    x: number
    y: number
    width: number
    height: number
  }

  /** Opens a panel surface. */
  export type OpenPanel = {
    surface: string
    session?: string | null
    fullscreen?: boolean
  }

  export type Overflow = "visible" | "hidden"

  /** Opens an overlay surface. */
  export type Overlay = {
    surface: string
    anchor: OverlayAnchor
    width: number
    height: number
  }

  /** Where an overlay's top left corner goes. */
  export type OverlayAnchor = {
    point: {
      x: number
      y: number
    }
  } | {
    node: {
      node: string
    }
  } | {
    edge: ScreenEdge
  } | {
    surface: {
      surface: string
      edge: ScreenEdge
    }
  }

  /** Every token of the page theme, by its path. */
  export type Palette = {
    mode: Mode
    colors: Record<string, Rgba>
  }

  /** A panel dialog, whose body is a `RenderNode`. */
  export type Panel = {
    key: string
    title: Span[]
    body: RenderNode
    size?: PanelSize
    subtitle?: string | null
    actions?: PanelAction[]
    binds?: PanelBind[]
    bleed?: boolean
    centered?: boolean
    bare?: boolean
    close?: string | null
    height?: number | null
    fit_screen?: boolean
  }

  /** A footer action of a panel. */
  export type PanelAction = {
    title: string
    action: Action
    key?: string | null
    color?: Color | null
    close?: boolean
  }

  /** A key of a panel. */
  export type PanelBind = {
    key: string
    title: string
    action: Action
  }

  /** How a panel surface shows. */
  export type PanelInput = {
    width: number
    fullscreen: boolean
    focused: boolean
    forced?: boolean
  }

  export type PanelSize = "medium" | "large" | "xlarge"

  /** A tool call of a session, whose output a node shows. */
  export type PartRef = {
    session: string
    part: string
  }

  /** A TUI plugin, as the host lists it. */
  export type PluginEntry = {
    key: string
    id: string
    origin: PluginOrigin
    status: PluginStatus
    target?: string | null
    active?: boolean
    slow?: string | null
  }

  export type PluginOrigin = "builtin" | "added" | "configured" | "external"

  export type PluginStatus = "active" | "inactive" | "skipped" | "failed" | "pending" | "declined"

  /** A pointer event on a node. */
  export type Pointer = {
    node: string
    kind: PointerKind
    x: number
    y: number
    screen_x: number
    screen_y: number
    button?: Button | null
    from?: Dragged | null
  }

  export type PointerKind = "down" | "up" | "drag" | "wheel-up" | "wheel-down" | "drop"

  export type Press = "down" | "up"

  /** The prompt's mode, and whether its details show. */
  export type PromptInput = {
    shell: boolean
    show_details: boolean
  }

  /** What a `render` and a `render-route` request answer. */
  export type Render = {
    type: "keep"
  } | {
    type: "hide"
  } | {
    node: RenderNode
    type: "show"
  }

  /** The node tree a render and a dialog body draw. */
  export type RenderNode = {
    row?: boolean
    gap?: number
    padding?: [number, number]
    justify?: Justify
    align?: Align
    bg?: Color | null
    layout?: Layout
    on_click?: Click | null
    children?: RenderNode[]
    border?: Border | null
    padding_sides?: Edges | null
    wrap?: boolean
    overflow?: Overflow
    type: "box"
  } | {
    spans: Span[]
    fg?: Color | null
    wrap?: Wrap
    truncate?: boolean
    selectable?: boolean
    hover_fg?: Color | null
    layout?: Layout
    on_click?: Click | null
    type: "text"
  } | {
    path: string
    type: "slot"
  } | {
    text: string
    type: "markdown"
  } | {
    label: string
    type: "spinner"
  }

  /** `#rrggbbaa`; the host writes lowercase. */
  export type Rgba = string

  /** A route of the TUI. */
  export type Route = {
    type: "home"
  } | {
    id: string
    type: "session"
  } | {
    id: string
    name: string
    type: "plugin"
  }

  /** Where a command holds: everywhere, on one of the plugin's routes, or in the host's base mode. */
  export type Scope = "global" | "base" | {
    route: string
  }

  export type ScreenEdge = "top" | "bottom" | "left" | "right"

  /** A scroll verb, an effect of a handler; the host clamps it to the content. */
  export type Scroll = {
    node: string
    align?: ScrollAlign
    type: "to"
  } | {
    offset: number
    type: "offset"
  } | {
    rows: number
    type: "by"
  } | {
    percent: number
    type: "page"
  } | {
    edge: Edge
    type: "edge"
  } | {
    group: string
    by: number
    inset?: number
    type: "step"
  } | {
    type: "forget"
  }

  /** Where a node goes when a `to` verb brings it into view. */
  export type ScrollAlign = {
    type: "start"
  } | {
    type: "keep"
  } | {
    inset?: number
    type: "nearest"
  }

  /** What the host tells a surface about its scrolls. */
  export type ScrollEvent = {
    scroll: string
    anchor: AnchorAt
    type: "landed"
  } | {
    scroll: string
    type: "user-scroll"
  }

  /** A select dialog. */
  export type Select = {
    title: string
    options: SelectOption[]
    action: Action
    placeholder?: string | null
    current?: string | null
    key?: string | null
    actions?: SelectAction[]
    binds?: PanelBind[]
    search?: string | null
    size?: PanelSize | null
    focus?: string | null
    query?: Action | null
    query_delay?: number
    filterless?: boolean
    empty?: Span | null
    note?: Span | null
    centered?: boolean
  }

  /** A footer action of a select. */
  export type SelectAction = {
    title: string
    action: Action
    key?: string | null
    hidden?: string[]
    primary?: boolean | null
    rowless?: boolean
    command?: string | null
    disabled?: boolean
    hidden_all?: boolean
  }

  /** A row of a select. */
  export type SelectOption = {
    title: string
    value: string
    description?: string | null
    footer?: string | null
    category?: string | null
    disabled?: boolean
    footer_color?: Color | null
    gutter?: Gutter | null
    action?: Action | null
    toggle?: string | null
    search_text?: string | null
  }

  /** A session and its status. */
  export type Session = {
    info: SessionInfo
    status: SessionStatus
  }

  export type SessionStatus = "idle" | "running"

  /** The sides a border draws; all of them when left out. */
  export type Sides = {
    top?: boolean
    right?: boolean
    bottom?: boolean
    left?: boolean
  }

  /** What a slot passes to what renders in it. */
  export type SlotInput = {
    session_id?: string | null
    prompt?: PromptInput | null
    width?: number
    height?: number
  }

  export type SlotKind = "prepend" | "append" | "before" | "after" | "replace"

  /** A sound. */
  export type Sound = {
    name: SoundName
    when: When
    volume?: number | null
  }

  export type SoundName = "default" | "question" | "permission" | "error" | "done" | "subagent_done"

  /** What a text-bearing node shows. */
  export type Source = {
    text: string
  } | {
    content: ContentRef
  } | {
    "part-output": PartRef
  }

  /** Styled text. */
  export type Span = {
    text: string
    fg?: Color | null
    bg?: Color | null
    bold?: boolean
    italic?: boolean
    underline?: boolean
    dim?: boolean
    strikethrough?: boolean
    link?: string | null
  }

  /** A row whose first child the user resizes. */
  export type Split = {
    at: number
    min?: number
  }

  /** What a surface's view gets besides the plugin's own state. */
  export type SurfaceInput = {
    width: number
    height: number
    palette: Palette
    full?: boolean
    panel?: PanelInput | null
    changed?: Changed
    slot?: SlotInput | null
  }

  /** Where a surface shows. */
  export type SurfacePlace = {
    name: string
    type: "route"
  } | {
    kind: SlotKind
    path: string
    type: "slot"
  } | {
    name: string
    type: "panel"
  } | {
    name: string
    type: "overlay"
  } | {
    name: string
    type: "dialog"
  }

  /** A session tab. */
  export type Tab = {
    session_id: string
    title?: string | null
    active?: boolean
    busy?: boolean
    attention?: boolean
    unread?: Unread | null
  }

  /** An edit of the session tabs. */
  export type TabEdit = {
    session: string
    type: "open"
  } | {
    session: string
    type: "focus"
  } | {
    session: string
    index: number
    type: "move"
  } | {
    session?: string | null
    type: "close"
  }

  /** What a verb or a read names: a scroll of the plugin's surface, or the transcript. */
  export type Target = {
    surface: string
    id: string
    type: "node"
  } | {
    type: "transcript"
  }

  export type TitleAlign = "left" | "center" | "right"

  /** A toast. */
  export type Toast = {
    variant: Variant
    message: string
    title?: string | null
    session?: string | null
  }

  export type Unread = "activity" | "error"

  export type Variant = "info" | "success" | "warning" | "error"

  export type When = "always" | "focused" | "blurred"

  /** A size in cells or in percent of the parent. */
  export type Width = {
    cells: number
  } | {
    percent: number
  }

  export type Wrap = "word" | "char" | "none"

  // The HTTP API's types (packages/protocol/openapi.json) -------------------------------------------------------

  type _Event1<Kind, Payload> = {
    id: EventID
    created: number
    metadata?: Record<string, unknown>
    type: Kind
    location?: ApiLocationRef
    data: Payload
  }

  type _Event2<Kind, Payload> = {
    id: EventID
    created: number
    metadata?: Record<string, unknown>
    type: Kind
    durable: {
      aggregateID: string
      seq: EventSeq
      version: EventVersionEncodedC77c5abcb68d
    }
    location?: ApiLocationRef
    data: Payload
  }

  type _Event3<Kind, Payload> = {
    id: EventID
    created: number
    metadata?: Record<string, unknown>
    type: Kind
    durable: {
      aggregateID: string
      seq: EventSeq
      version: EventVersionEncodedC3ea984aceae
    }
    location?: ApiLocationRef
    data: Payload
  }

  type _Event4<Kind, Payload> = {
    id: EventID
    metadata?: Record<string, unknown> | null
    location?: LocationPublicRef | null
    type: Kind
    data: Payload
  }

  export type AbsolutePath = string

  export type AgentColor = string

  export type AgentID = string

  export type AgentInfo = {
    id: AgentID
    name: string
    model?: ModelRef
    request: ProviderRequest
    system?: string
    instructions?: string | {
      selected: string
      unselected: string
    }
    description?: string
    mode: "subagent" | "primary" | "all"
    hidden: boolean
    color?: AgentColor
    steps?: number
    permissions: PermissionRuleset
  }

  export type AgentUpdated = _Event1<"agent.updated", unknown>

  export type ApiLocationRef = {
    directory: AbsolutePath
    workspaceID?: WorkspaceID
  }

  export type ApiSessionStatus = {
    type: "idle"
  } | {
    type: "retry"
    attempt: number
    message: string
    action?: {
      reason: string
      provider: string
      title: string
      message: string
      label: string
      link?: string
    }
    next: number
  } | {
    type: "busy"
  }

  export type ArtifactCapability = "static" | "spa" | "server-code" | "sqlite" | "kv" | "blob" | "cron" | "durable-objects"

  export type ArtifactContent = {
    info: ArtifactInfo
    files: Record<string, string>
    omitted: Record<string, number>
    source: "live" | "snapshot"
  }

  export type ArtifactID = string

  export type ArtifactInfo = {
    id: ArtifactID
    provider: ArtifactProviderIDEncoded
    sessionID?: SessionID
    title: string
    entry: string
    url: string
    visibility?: ArtifactVisibility
    time: ArtifactTime
  }

  export type ArtifactProvider = {
    id: ArtifactProviderIDEncoded
    name: string
    capabilities: ArtifactCapability[]
    audiences: ArtifactVisibility[]
    defaultAudience: ArtifactVisibility
    default: boolean
  }

  export type ArtifactProviderIDEncoded = string

  export type ArtifactTime = {
    created: number
    updated: number
  }

  export type ArtifactUpdated = _Event1<"artifact.updated", unknown>

  export type ArtifactVisibility = "local" | "private" | "public"

  export type AutomationAction = AutomationActionPrompt | AutomationActionCode | AutomationActionShell

  export type AutomationActionCode = {
    type: "code"
    code: string
    args?: unknown
    state: unknown
    timeout?: number
  }

  export type AutomationActionInput = AutomationPromptActionInput | AutomationCodeActionInput | AutomationShellActionInput

  export type AutomationActionPrompt = {
    type: "prompt"
    prompt: string
    to: AutomationTarget
  }

  export type AutomationActionShell = {
    type: "shell"
    command: string
    timeout?: number
  }

  export type AutomationActionUpdate = AutomationActionUpdatePrompt | AutomationActionUpdateCode | AutomationActionUpdateShell

  export type AutomationActionUpdateCode = {
    type: "code"
    code?: string
    args?: unknown
    timeout?: number | null
    state?: unknown
  }

  export type AutomationActionUpdatePrompt = {
    type: "prompt"
    prompt?: string
    to?: AutomationTarget
  }

  export type AutomationActionUpdateShell = {
    type: "shell"
    command?: string
    timeout?: number | null
  }

  export type AutomationCodeActionInput = {
    type: "code"
    code: unknown
    args?: unknown
    state?: unknown
    timeout?: number
  }

  export type AutomationDoneReason = "finished" | "expired"

  /** A duration such as "90 seconds", "5 minutes" or "2 hours". */
  export type AutomationDuration = string

  export type AutomationID = string

  export type AutomationInfo = {
    id: AutomationID
    name: string
    projectID: ProjectID
    sessionID?: SessionID
    directory: AbsolutePath
    schedule: AutomationSchedule
    action: AutomationAction
    running: boolean
    runCount: number
    last?: AutomationLastResult
    time: AutomationTime
  }

  export type AutomationLastResult = AutomationLastResultFired | AutomationLastResultLate | AutomationLastResultSkipped | AutomationLastResultFailed | AutomationLastResultDisabled | AutomationLastResultExpired

  export type AutomationLastResultDisabled = {
    type: "disabled"
    at?: number
  }

  export type AutomationLastResultExpired = {
    type: "expired"
    at?: number
  }

  export type AutomationLastResultFailed = {
    type: "failed"
    at?: number
    output?: string
  }

  export type AutomationLastResultFired = {
    type: "fired"
    at?: number
    output?: string
    sessionID?: SessionID
  }

  export type AutomationLastResultLate = {
    type: "late"
    at?: number
    output?: string
    sessionID?: SessionID
  }

  export type AutomationLastResultSkipped = {
    type: "skipped"
    at?: number
    output?: string
  }

  /** Opaque pagination cursor returned as cursor.next in the previous response. */
  export type AutomationListCursor = string

  export type AutomationListResponse = {
    data: AutomationInfo[]
    cursor: {
      next?: AutomationListCursor | null
    }
  }

  export type AutomationOutcome = "fired" | "late" | "skipped" | "disabled" | "failed" | "expired"

  export type AutomationPromptActionInput = {
    type: "prompt"
    prompt: unknown
    to?: AutomationTarget
  }

  export type AutomationSchedule = AutomationScheduleTimer | AutomationScheduleWatch

  export type AutomationScheduleTimer = {
    type: "timer"
    trigger: AutomationTimerTrigger
    state: AutomationTimerState
  }

  export type AutomationScheduleWatch = {
    type: "watch"
    trigger: AutomationTriggerEvent
    state: AutomationWatchState
  }

  export type AutomationShellActionInput = {
    type: "shell"
    command: unknown
    timeout?: number
  }

  export type AutomationStatus = "active" | "paused" | "done"

  export type AutomationTarget = AutomationTargetSession | AutomationTargetSubagent

  export type AutomationTargetSession = {
    type: "session"
    sessionID: SessionID
  }

  export type AutomationTargetSubagent = {
    type: "subagent"
    agent: AgentID
    model?: ModelRef
  }

  export type AutomationTime = {
    created: number
    updated: number
    expires?: number
    lastRun?: number
  }

  export type AutomationTimerState = AutomationTimerStateActive | AutomationTimerStatePaused | AutomationTimerStateDone

  export type AutomationTimerStateActive = {
    type: "active"
    nextDue: number
  }

  export type AutomationTimerStateDone = {
    type: "done"
    reason: AutomationDoneReason
  }

  export type AutomationTimerStatePaused = {
    type: "paused"
    nextDue: number
  }

  export type AutomationTimerTrigger = AutomationTriggerAt | AutomationTriggerEvery | AutomationTriggerCron

  export type AutomationTriggerAt = {
    type: "at"
    at: number
  }

  export type AutomationTriggerCron = {
    type: "cron"
    cron: unknown
    tz: unknown
  }

  export type AutomationTriggerEvent = {
    type: "event"
    server: string
    event: string
    args?: Record<string, unknown>
  }

  export type AutomationTriggerEvery = {
    type: "every"
    every: unknown
  }

  export type AutomationWatchState = AutomationWatchStateActive | AutomationWatchStatePaused | AutomationWatchStateDone

  export type AutomationWatchStateActive = {
    type: "active"
  }

  export type AutomationWatchStateDone = {
    type: "done"
    reason: AutomationDoneReason
  }

  export type AutomationWatchStatePaused = {
    type: "paused"
  }

  export type BlobAudio = {
    type: "audio"
    id: BlobID
    sessionID?: SessionID | null
    mime: string
    bytes: number
    name?: string | null
    metadata?: BlobMetadata | null
    time: {
      created: number
      updated: number
    }
    durationMs?: number | null
  }

  export type BlobFile = {
    type: "file"
    id: BlobID
    sessionID?: SessionID | null
    mime: string
    bytes: number
    name?: string | null
    metadata?: BlobMetadata | null
    time: {
      created: number
      updated: number
    }
  }

  /** A stored blob, such as a generated video or an uploaded image */
  export type BlobID = string

  export type BlobImage = {
    type: "image"
    id: BlobID
    sessionID?: SessionID | null
    mime: string
    bytes: number
    name?: string | null
    metadata?: BlobMetadata | null
    time: {
      created: number
      updated: number
    }
    size?: BlobSize | null
  }

  export type BlobInfo = BlobImage | BlobVideo | BlobAudio | BlobFile

  /** Opaque pagination cursor returned as cursor.previous or cursor.next in the previous response. */
  export type BlobListCursor = string

  export type BlobListResponse = {
    data: BlobInfo[]
    cursor: {
      previous?: BlobListCursor | null
      next?: BlobListCursor | null
    }
  }

  export type BlobMetadata = Record<string, unknown>

  /** Display size in pixels, rotation applied, read from the bytes when stored */
  export type BlobSize = {
    width: number
    height: number
  }

  export type BlobVideo = {
    type: "video"
    id: BlobID
    sessionID?: SessionID | null
    mime: string
    bytes: number
    name?: string | null
    metadata?: BlobMetadata | null
    time: {
      created: number
      updated: number
    }
    size?: BlobSize | null
    durationMs?: number | null
  }

  export type BrowserTunnelTarget = {
    host: string
    port: number
  }

  export type BrowserTunnelToken = {
    ticket: string
    expiresIn: number
    protocol: 1
    path: "/api/experimental/browser/tunnel"
  }

  export type CommandInfo = {
    name: string
    description?: string
  }

  export type CommandUpdated = _Event1<"command.updated", unknown>

  export type ConfigAgentEncoded = {
    model?: ConfigModelShort | {
      providerID: string
      model: string
      variant?: string
    }
    request?: {
      headers?: Record<string, string>
      body?: Record<string, unknown>
    }
    system?: string
    description?: string
    mode?: "subagent" | "primary" | "all"
    hidden?: boolean
    color?: string
    steps?: number
    disabled?: boolean
    permissions?: PermissionRuleset
  }

  export type ConfigCommandEncoded = {
    template: string
    description?: string
    agent?: string
    model?: ConfigModelShort | {
      providerID: string
      model: string
      variant?: string
    }
    subagent?: boolean
    subtask?: boolean
  }

  export type ConfigCompactionPercent = string

  export type ConfigDirectoryEncoded = {
    type: "directory"
    path: AbsolutePath
  }

  export type ConfigDocumentEncoded = {
    type: "document"
    path?: AbsolutePath
    info: ConfigInfoEncoded
  }

  export type ConfigEntry = ConfigDocumentEncoded | ConfigDirectoryEncoded

  export type ConfigFormatterEntryEncoded = {
    disabled?: boolean
    command?: string[]
    environment?: Record<string, string>
    extensions?: string[]
  }

  export type ConfigIdentityCommandEncoded = {
    type: "command"
    name: string
    command: string[]
  }

  export type ConfigIdentityOidcEncoded = {
    type: "oidc"
    name: string
    issuer: string
    client_id: string
    client_secret?: string
    scope?: string
    token?: ConfigIdentityToken
    callback_port?: number
    redirect_uri?: string
  }

  /** Which token to send: "access" (default), the access token, or "id", the OpenID Connect ID token, for gateways that validate ID tokens. */
  export type ConfigIdentityToken = "access" | "id"

  export type ConfigInfoEncoded = {
    $schema?: string
    shell?: string
    model?: ConfigModelShort | {
      providerID: string
      model: string
      variant?: string
    }
    default_agent?: string
    update?: "disable" | "notify" | "auto"
    share?: "manual" | "auto" | "disabled"
    enterprise?: {
      url?: string
    }
    username?: string
    timezone?: string
    automations?: boolean
    permissions?: PermissionRuleset
    policies?: Array<{
      action: "provider.use" | "tool.use" | "experimental.tool.auto" | "experimental.permission.save" | "experimental.server.pair" | "integration.connect" | "integration.use" | "mcp.use" | "skill.use" | "plugin.use" | "websearch.use"
      resource: string
      effect: "allow" | "deny"
    }>
    agents?: Record<string, ConfigAgentEncoded>
    snapshots?: boolean
    watcher?: {
      ignore?: string[]
    }
    formatter?: boolean | Record<string, ConfigFormatterEntryEncoded>
    lsp?: boolean | Record<string, {
      disabled: true
    } | ConfigLSPServerEncoded>
    media?: {
      image?: {
        auto_resize?: boolean
        max_width?: number
        max_height?: number
        max_base64_bytes?: number
      }
    }
    tool_output?: {
      max_lines?: number
      max_bytes?: number
    }
    mcp?: {
      timeout?: {
        startup?: number
        catalog?: number
        execution?: number
      }
      servers?: Record<string, McpLocalConfigEncoded | McpRemoteConfigEncoded | {
        disabled: true
      }>
    }
    compaction?: {
      auto?: boolean
      background?: boolean
      keep?: {
        tokens?: number
      }
      buffer?: ConfigCompactionPercent | number
    }
    skills?: string[]
    commands?: Record<string, ConfigCommandEncoded>
    instructions?: string[]
    references?: Record<string, string | ConfigReferenceGitEncoded | ConfigReferenceLocalEncoded>
    websearch?: false | ConfigWebSearchInfoEncoded
    plugins?: Array<string | ConfigPluginEntryEncoded>
    worktree?: ConfigWorktree
    warming?: boolean | ConfigWarmingEncoded
    providers?: Record<string, ConfigProviderEncoded>
    identities?: Record<string, ConfigIdentityOidcEncoded | ConfigIdentityCommandEncoded>
    experimental?: {
      portable_shell_scanner?: boolean
      codemode_vm?: boolean
      session_tools?: boolean
      all_flags?: boolean
      todo?: boolean
      media_blob?: boolean
      session_asset?: boolean
      artifacts?: boolean
      console_watches?: boolean
      model_promotions?: boolean
      model_speeds?: boolean
      codemode_repl?: boolean
      codemode_agents?: boolean
      devices?: boolean
      home_memory?: boolean
      project_overlay?: boolean
      sqlite_fts?: boolean
      portkey?: boolean
      bifrost?: boolean
      rich_media?: boolean
      mcp_apps?: boolean
      sidebar_multi_select?: boolean
      side_threads?: boolean
      remote_gui_plugins?: boolean
      full_codemode?: boolean | Record<string, boolean>
      video_generate?: boolean | {
        model?: ConfigModelShort | {
          providerID: string
          model: string
          variant?: string
        }
        duration?: number
      }
      part_rows?: boolean
      image_generate?: boolean | {
        model?: ConfigModelShort | {
          providerID: string
          model: string
          variant?: string
        }
      }
      subagent_depth?: number
      location_idle_timeout?: string | false
      device_relays?: string[] | false
      policies?: Array<{
        action: "provider.use" | "tool.use" | "experimental.tool.auto" | "experimental.permission.save" | "experimental.server.pair" | "integration.connect" | "integration.use" | "mcp.use" | "skill.use" | "plugin.use" | "websearch.use"
        resource: string
        effect: "allow" | "deny"
      }>
    }
  }

  export type ConfigLSPServerEncoded = {
    command: string[]
    extensions?: string[]
    disabled?: boolean
    env?: Record<string, string>
    initialization?: Record<string, unknown>
  }

  export type ConfigModelCapabilities = {
    tools?: boolean
    freeform?: ToolFreeformFormat[]
    input?: string[]
    output?: string[]
    temperature?: boolean
    reasoning?: ConfigModelReasoning
  }

  export type ConfigModelCostEncoded = {
    tier?: {
      type: "context"
      size: number
    }
    input: MoneyUSDPerMillionTokens
    output: MoneyUSDPerMillionTokens
    cache?: {
      read?: MoneyUSDPerMillionTokens
      write?: MoneyUSDPerMillionTokens
    }
  }

  export type ConfigModelEncoded = {
    modelID?: string
    type?: ModelType
    family?: string
    name?: string
    releaseDate?: string
    compatibility?: ModelCompatibility
    package?: string
    realtime?: ModelRealtime
    settings?: ConfigModelSettings
    headers?: Record<string, string>
    body?: Record<string, unknown>
    capabilities?: ConfigModelCapabilities
    variants?: Array<{
      id: string
      settings?: ConfigModelVariantSettings
      headers?: Record<string, string>
      body?: Record<string, unknown>
    }>
    cost?: ConfigModelCostEncoded | ConfigModelCostEncoded[]
    disabled?: boolean
    limit?: {
      context?: number
      input?: number
      output?: number
    }
  }

  export type ConfigModelReasoning = {
    supported: false
  } | {
    supported: true
    toggle?: boolean
    effort?: string[]
    budget?: {
      min?: number
      max?: number
    }
  }

  export type ConfigModelSettings = Record<string, unknown>

  export type ConfigModelShort = string

  export type ConfigModelVariantSettings = Record<string, unknown>

  export type ConfigPluginEntryEncoded = {
    package: string
    options?: Record<string, unknown>
  }

  /** How to read the gateway's model list: `openai` reads model IDs, `openrouter` also limits, modalities, tool and reasoning support and prices, `litellm` reads LiteLLM's `/v1/model/info`. */
  export type ConfigProviderDiscoveryFormat = "openai" | "openrouter" | "litellm"

  export type ConfigProviderEncoded = {
    canonical?: ProviderID
    name?: string
    env?: string[]
    package?: string
    compatibility?: ProviderCompatibility
    settings?: ConfigProviderSettings
    headers?: Record<string, string>
    body?: Record<string, unknown>
    identity?: string
    discovery?: {
      format: ConfigProviderDiscoveryFormat
      path?: string
    }
    models?: Record<string, ConfigModelEncoded>
  }

  export type ConfigProviderSettings = Record<string, unknown>

  export type ConfigReferenceGitEncoded = {
    repository: string
    branch?: string
    description?: string
    hidden?: boolean
  }

  export type ConfigReferenceLocalEncoded = {
    path: string
    description?: string
    hidden?: boolean
  }

  export type ConfigShellOption = {
    path: string
    name: string
    acceptable: boolean
  }

  export type ConfigUpdated = _Event1<"config.updated", unknown>

  export type ConfigWarmingEncoded = {
    prompt?: string
    interval?: "auto" | string
    duration?: string
  }

  export type ConfigWebSearchInfoEncoded = {
    provider: "random" | WebSearchID
  }

  export type ConfigWorktree = {
    directory: string
  }

  export type ConnectionCredentialInfo = {
    type: "credential"
    id: CredentialID
    label: string
    method: "key" | "oauth" | "external"
    status?: ConnectionStatus
    experimental?: {
      identity?: string
    }
  }

  export type ConnectionEnvInfo = {
    type: "env"
    name: string
    status?: ConnectionStatus
  }

  export type ConnectionInfo = ConnectionCredentialInfo | ConnectionEnvInfo

  export type ConnectionStatus = {
    status: "needs_auth"
    message: string
    url?: string
  }

  export type CredentialEntry = {
    id: CredentialID
    integrationID: IntegrationID
    label: string
    active: boolean
    value: CredentialValue
  }

  export type CredentialExternal = {
    type: "external"
    methodID: IntegrationMethodID
    metadata?: Record<string, unknown>
  }

  export type CredentialID = string

  export type CredentialKey = {
    type: "key"
    key: string
    metadata?: Record<string, unknown>
  }

  export type CredentialOAuth = {
    type: "oauth"
    methodID: IntegrationMethodID
    refresh: string
    access: string
    expires: number
    metadata?: Record<string, unknown>
  }

  export type CredentialSwitched = _Event1<"credential.switched", {
    integrationID: IntegrationID
    credentialID: CredentialID | null
  }>

  export type CredentialUpdated = _Event1<"credential.updated", {
    integrationID: IntegrationID
    credentialID: CredentialID
  }>

  export type CredentialValue = CredentialOAuth | CredentialKey | CredentialExternal

  export type DeviceAddResult = {
    id: string
    code: string
    expires_in: number
  }

  export type DeviceCapability = "client" | "worker"

  export type DeviceFileEntry = {
    path: string
    type: "file" | "directory"
  }

  export type DeviceFileTicket = {
    url: string
    expires?: number | null
  }

  export type DeviceInfo = {
    id: string
    name?: string | null
    role: string
    kind: DeviceKind
    capabilities?: DeviceCapability[] | null
    workerId?: string | null
    platform?: string | null
    pairedAt?: number | null
    lastSeen?: number | null
    current: boolean
    status: DeviceStatus
    runningProcesses?: number | null
  }

  export type DeviceKind = "worker" | "client" | "legacy"

  export type DevicePairState = "pending" | "paired" | "cancelled" | "expired" | "guess_limit" | "policy"

  export type DevicePairStatus = {
    id: string
    status: DevicePairState
    device?: DeviceSummary | null
  }

  export type DeviceSelfWorkerResult = {
    id: string
    assignedName: string
    workerId: string
    serverPub: string
    relayUrls: string[]
  }

  export type DeviceStatus = {
    type: "unpaired"
  } | {
    type: "offline"
  } | {
    type: "online"
    os?: string
    arch?: string
    version?: string
    connection?: DeviceTransport
  } | {
    type: "incompatible"
    reason: MachineRefusal
  }

  export type DeviceSummary = {
    id: string
    name?: string | null
    role: string
    kind: DeviceKind
    platform?: string | null
  }

  export type DeviceTransport = {
    type: "p2p"
    route?: {
      path: "direct" | "relayed"
      rtt?: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    type: "websocket"
  } | {
    type: "http"
  } | {
    type: "blood-p2p"
    route?: {
      path: "direct" | "relayed"
      rtt: number | "Infinity" | "-Infinity" | "NaN"
    }
  }

  export type DeviceUpdateResult = {
    device: string
    version: MachineVersion
    state: MachineUpdateState
    runningProcesses?: number
    activeForwards?: number
  }

  export type EventID = string

  export type EventSeq = number

  export type EventVersionEncodedC3ea984aceae = 2

  export type EventVersionEncodedC77c5abcb68d = 1

  export type ExperimentalAutomationAction = ExperimentalAutomationActionPrompt | ExperimentalAutomationActionCode | ExperimentalAutomationActionShell

  export type ExperimentalAutomationActionCode = {
    type: "code"
    code: string
    args?: unknown
  }

  /** What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs Code Mode; { type: "shell", command } runs a fixed shell command. */
  export type ExperimentalAutomationActionInput = ExperimentalAutomationPromptActionInput | ExperimentalAutomationCodeActionInput | ExperimentalAutomationShellActionInput

  export type ExperimentalAutomationActionPrompt = {
    type: "prompt"
    prompt: string
    to: ExperimentalAutomationTarget
  }

  export type ExperimentalAutomationActionShell = {
    type: "shell"
    command: string
  }

  export type ExperimentalAutomationCodeActionInput = {
    type: "code"
    code: string
    args?: unknown
  }

  export type ExperimentalAutomationInfo = {
    id: AutomationID
    name: string
    projectID: ProjectID
    sessionID?: SessionID
    directory: string
    trigger: ExperimentalAutomationTrigger1
    tz: string
    action: ExperimentalAutomationAction
    expires?: number
    status: AutomationStatus
    nextDueAt?: number
    runCount: number
    lastRunAt?: number
    lastOutcome?: AutomationOutcome
    lastOutput?: string
    timeout?: AutomationDuration
    running?: boolean
    state?: unknown
    time: {
      created: number
      updated: number
    }
  }

  export type ExperimentalAutomationPromptActionInput = {
    type: "prompt"
    prompt: string
    to?: ExperimentalAutomationTarget
  }

  export type ExperimentalAutomationShellActionInput = {
    type: "shell"
    command: string
  }

  export type ExperimentalAutomationTarget = {
    session: SessionID
    subagent?: unknown
    model?: unknown
  } | {
    subagent: AgentID
    session?: unknown
    model?: string
  }

  /** When it runs: { type: "at", at: "in 20 minutes" | "2026-10-27T09:00" }, { type: "every", every: "1 hour" } or { type: "cron", cron: "0 9 * * 1-5" }, each with an optional tz. Or { type: "event", server, event, args? } for an event from a connected MCP server. */
  export type ExperimentalAutomationTrigger = ExperimentalAutomationTriggerAt | ExperimentalAutomationTriggerEvery | ExperimentalAutomationTriggerCron | ExperimentalAutomationTriggerEvent

  export type ExperimentalAutomationTrigger1 = ExperimentalAutomationTriggerAt | ExperimentalAutomationTriggerEvery | ExperimentalAutomationTriggerCron | ExperimentalAutomationTriggerEvent

  export type ExperimentalAutomationTriggerAt = {
    type: "at"
    at: string
    tz?: string
  }

  export type ExperimentalAutomationTriggerCron = {
    type: "cron"
    cron: string
    tz?: string
  }

  export type ExperimentalAutomationTriggerEvent = {
    type: "event"
    server: string
    event: string
    args?: Record<string, unknown>
  }

  export type ExperimentalAutomationTriggerEvery = {
    type: "every"
    every: AutomationDuration
    tz?: string
  }

  export type ExperimentalJobUpdated = _Event1<"experimental.job.updated", {
    info: JobInfo
  }>

  export type ExperimentalMcpEvent = _Event1<"experimental.mcp.event", {
    id: string
    server: string
    name: string
    eventId: string
    timestamp: string
    data: unknown
    cursor: string | null
    truncated?: boolean | null
  }>

  export type ExperimentalPushUpdated = _Event1<"experimental.push.updated", unknown>

  export type ExperimentalSpaceDeleted = _Event1<"experimental.space.deleted", {
    space: SpaceName
    key: SpaceKey
    revision: SpaceRevision
  }>

  export type ExperimentalSpaceResync = _Event1<"experimental.space.resync", {
    space: SpaceName
  }>

  export type ExperimentalSpaceUpdated = _Event1<"experimental.space.updated", {
    space: SpaceName
    key: SpaceKey
    value: SpaceValue
    revision: SpaceRevision
  }>

  export type FileDiffInfo = {
    file: string
    patch: string
    additions: number
    deletions: number
    status: "added" | "deleted" | "modified"
    more?: true
  }

  export type FileSystemEntry = {
    path: RelativePath
    type: "file" | "directory"
  }

  export type FileSystemWrite = {
    path: AbsolutePath
  }

  export type FilesystemChanged = _Event1<"filesystem.changed", {
    file: string
    event: "add" | "change" | "unlink"
  }>

  export type FormAnswer = Record<string, FormValue>

  export type FormAnswer1 = Record<string, FormValue1>

  export type FormBooleanField = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen[]
    type: "boolean"
    default?: boolean
  }

  export type FormBooleanField1 = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen1[]
    type: "boolean"
    default?: boolean
  }

  export type FormCancelled = _Event1<"form.cancelled", {
    id: FormID
    sessionID: string
  }>

  export type FormCreated = _Event1<"form.created", {
    form: FormInfo1
  }>

  export type FormDetail = {
    id: FormID
    sessionID: string
    title: string
    metadata?: FormMetadata
    fields: FormFields
    state: FormState
  }

  export type FormExternalField = {
    key: string
    type: "external"
    url: string
    title?: string
    description?: string
  }

  export type FormField = FormStringField | FormNumberField | FormIntegerField | FormBooleanField | FormMultiselectField | FormExternalField

  export type FormField1 = FormStringField1 | FormNumberField1 | FormIntegerField1 | FormBooleanField1 | FormMultiselectField1 | FormExternalField

  export type FormFields = [FormField, ...FormField[]]

  export type FormFields1 = [FormField1, ...FormField1[]]

  export type FormID = string

  export type FormInfo = {
    id: FormID
    sessionID: string
    title: string
    metadata?: FormMetadata
    fields: FormFields
  }

  export type FormInfo1 = {
    id: FormID
    sessionID: string
    title: string
    metadata?: FormMetadata
    fields: FormFields1
  }

  export type FormIntegerField = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen[]
    type: "integer"
    minimum?: number | "Infinity" | "-Infinity" | "NaN"
    maximum?: number | "Infinity" | "-Infinity" | "NaN"
    default?: number | "Infinity" | "-Infinity" | "NaN"
  }

  export type FormIntegerField1 = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen1[]
    type: "integer"
    minimum?: number | "NaN" | "Infinity" | "-Infinity"
    maximum?: number | "NaN" | "Infinity" | "-Infinity"
    default?: number | "NaN" | "Infinity" | "-Infinity"
  }

  export type FormMetadata = Record<string, unknown>

  export type FormMultiselectField = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen[]
    type: "multiselect"
    options: FormOption[]
    minItems?: number
    maxItems?: number
    custom?: boolean
    default?: string[]
  }

  export type FormMultiselectField1 = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen1[]
    type: "multiselect"
    options: FormOption[]
    minItems?: number
    maxItems?: number
    custom?: boolean
    default?: string[]
  }

  export type FormNumberField = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen[]
    type: "number"
    minimum?: number | "Infinity" | "-Infinity" | "NaN"
    maximum?: number | "Infinity" | "-Infinity" | "NaN"
    default?: number | "Infinity" | "-Infinity" | "NaN"
  }

  export type FormNumberField1 = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen1[]
    type: "number"
    minimum?: number | "NaN" | "Infinity" | "-Infinity"
    maximum?: number | "NaN" | "Infinity" | "-Infinity"
    default?: number | "NaN" | "Infinity" | "-Infinity"
  }

  export type FormOption = {
    value: string
    label: string
    description?: string
  }

  export type FormReplied = _Event1<"form.replied", {
    id: FormID
    sessionID: string
    answer: FormAnswer1
  }>

  export type FormState = {
    status: "pending"
  } | {
    status: "answered"
    answer: FormAnswer
  } | {
    status: "cancelled"
    message?: string
  }

  export type FormStringField = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen[]
    type: "string"
    format?: "email" | "uri" | "date" | "date-time"
    minLength?: number
    maxLength?: number
    pattern?: string
    placeholder?: string
    default?: string
    options?: FormOption[]
    custom?: boolean
  }

  export type FormStringField1 = {
    key: string
    title?: string
    description?: string
    required?: boolean
    hidden?: boolean
    when?: FormWhen1[]
    type: "string"
    format?: "email" | "uri" | "date" | "date-time"
    minLength?: number
    maxLength?: number
    pattern?: string
    placeholder?: string
    default?: string
    options?: FormOption[]
    custom?: boolean
  }

  export type FormValue = string | number | "Infinity" | "-Infinity" | "NaN" | boolean | string[]

  export type FormValue1 = string | number | "NaN" | "Infinity" | "-Infinity" | boolean | string[]

  export type FormWhen = {
    key: string
    op: "eq" | "neq"
    value: string | number | "Infinity" | "-Infinity" | "NaN" | boolean
  }

  export type FormWhen1 = {
    key: string
    op: "eq" | "neq"
    value: string | number | "NaN" | "Infinity" | "-Infinity" | boolean
  }

  export type GenerateChoiceAnswer = {
    type: "choice"
    name: string
    choice: GenerateChoiceValue
    probabilities: Array<{
      value: GenerateChoiceValue
      probability: number
    }>
    confidence: number
  }

  /** Pick one value from a fixed set */
  export type GenerateChoiceQuestion = {
    type: "choice"
    name: string
    instructions: string
    choices: Array<{
      value: GenerateChoiceValue
      description?: string
    }>
  }

  /** Choice values are typed: true and "true" are different values */
  export type GenerateChoiceValue = string | boolean

  export type GenerateDecisionAnswer = GeneratePredicateAnswer | GenerateChoiceAnswer | GenerateScoreAnswer | GenerateErrorAnswer

  export type GenerateDecisionFilePart = {
    type: "file"
    data: PromptBase64
    mime: string
    name?: string
  }

  export type GenerateDecisionJsonPart = {
    type: "json"
    value: unknown
  }

  export type GenerateDecisionPart = GenerateDecisionTextPart | GenerateDecisionJsonPart | GenerateDecisionFilePart

  export type GenerateDecisionQuestion = GeneratePredicateQuestion | GenerateChoiceQuestion | GenerateScoreQuestion

  export type GenerateDecisionResult = {
    answers: GenerateDecisionAnswer[]
    cost?: MoneyUSD
    tokens?: GenerateUsage
    native?: GenerateNative
  }

  export type GenerateDecisionTextPart = {
    type: "text"
    text: string
  }

  /** This one question has no answer; the other answers still came back */
  export type GenerateErrorAnswer = {
    type: "error"
    name: string
    reason: string
    message?: string
  }

  export type GenerateFile = {
    data: PromptBase64
    mime: string
    name?: string
  }

  /** Aspect ratio as width:height, for example 16:9 */
  export type GenerateImageAspect = string

  export type GenerateImageFile = {
    data: PromptBase64
    mime: string
    name?: string
  }

  export type GenerateImageOutput = {
    type: "image"
    data: PromptBase64
    mime: string
    name?: string
  }

  /** Size tier such as 1K, 2K or 4K; 1K is about as many pixels as 1024x1024 at the requested aspect */
  export type GenerateImageResolution = "1K" | "2K" | "4K" | string

  export type GenerateImageResult = {
    images: GenerateImageOutput[]
    cost?: MoneyUSD
    tokens?: GenerateUsage
    native?: GenerateNative
    warnings?: string[]
  }

  /** Provider-specific data the shared fields do not cover */
  export type GenerateNative = Record<string, unknown>

  export type GeneratePredicateAnswer = {
    type: "predicate"
    name: string
    probability: number
  }

  /** The probability that a statement is true */
  export type GeneratePredicateQuestion = {
    type: "predicate"
    name: string
    instructions: string
    criteria?: {
      true?: string
      false?: string
    }
  }

  export type GenerateScoreAnswer = {
    type: "score"
    name: string
    score: number
    probabilities: Array<{
      value: number
      label: string
      probability: number
    }>
    confidence: number
  }

  /** Place the input on ordered levels, lowest first */
  export type GenerateScoreQuestion = {
    type: "score"
    name: string
    instructions: string
    levels: Array<{
      label: string
      description?: string
    }>
  }

  export type GenerateTranscriptionResult = {
    text: string
    language?: string
    duration?: number
    segments?: GenerateTranscriptionTiming[]
    words?: GenerateTranscriptionTiming[]
    cost?: MoneyUSD
    tokens?: GenerateUsage
    native?: GenerateNative
  }

  export type GenerateTranscriptionTiming = {
    text: string
    startSeconds: number
    endSeconds: number
  }

  /** Token counts, when the provider reports them */
  export type GenerateUsage = {
    input?: number
    output?: number
  }

  /** Aspect ratio as width:height, or auto to follow the start image */
  export type GenerateVideoAspect = GenerateImageAspect | "auto"

  export type GenerateVideoCompleted = {
    id: GenerateVideoID
    status: "completed"
    blobs: BlobInfo[]
  }

  export type GenerateVideoError = {
    id: GenerateVideoID
    status: "error"
    error: string
    reason: GenerateVideoErrorReason
  }

  /** failed: the provider failed the job. cancelled: the provider cancelled it. expired: the provider expired it. unknown: the provider gave no result in time */
  export type GenerateVideoErrorReason = "failed" | "cancelled" | "expired" | "unknown"

  export type GenerateVideoID = string

  export type GenerateVideoJob = GenerateVideoRunning | GenerateVideoCompleted | GenerateVideoError

  export type GenerateVideoResolution = "480p" | "720p" | "1080p" | "4k" | string

  export type GenerateVideoRunning = {
    id: GenerateVideoID
    status: "running"
  }

  export type InstallationUpdateAvailable = _Event1<"installation.update-available", {
    version: string
  }>

  export type InstallationUpdated = _Event1<"installation.updated", {
    version: string
  }>

  export type InstructionEntryInfo = {
    key: InstructionEntryKey
    value: unknown
  }

  /** Instruction entry key (lowercase alphanumerics plus . _ -) */
  export type InstructionEntryKey = string

  export type InstructionEntrySnapshot = Array<{
    key: InstructionEntryKey
    value: unknown
    removed: boolean
  }>

  export type InstructionHash = string

  export type IntegrationAttemptEncoded = {
    attemptID: IntegrationAttemptID
    url: string
    instructions: string
    mode: "auto" | "code"
    paste?: true
    notice?: string
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  }

  export type IntegrationAttemptID = string

  export type IntegrationAttemptStatus = {
    status: "pending"
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "complete"
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "failed"
    message: string
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "expired"
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  }

  export type IntegrationCommandAttempt = {
    attemptID: IntegrationAttemptID
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  }

  export type IntegrationCommandAttemptStatus = {
    status: "pending"
    message?: string
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "complete"
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "failed"
    message: string
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  } | {
    status: "expired"
    time: {
      created: number | "Infinity" | "-Infinity" | "NaN"
      expires: number | "Infinity" | "-Infinity" | "NaN"
    }
  }

  export type IntegrationCommandMethod = {
    id: IntegrationMethodID
    type: "command"
    label: string
    command: string[]
  }

  export type IntegrationEnvMethod = {
    type: "env"
    names: string[]
  }

  export type IntegrationExternalMethod = {
    id: IntegrationMethodID
    type: "external"
    label: string
    form?: FormFields
  }

  export type IntegrationID = string

  export type IntegrationInfo = {
    id: IntegrationID
    name: string
    metadata?: Record<string, unknown>
    methods: IntegrationMethod[]
    connections: ConnectionInfo[]
    experimental?: {
      status?: ConnectionStatus
    }
  }

  export type IntegrationKeyMethod = {
    type: "key"
    label?: string
    form?: FormFields
  }

  export type IntegrationMethod = IntegrationOAuthMethod | IntegrationCommandMethod | IntegrationKeyMethod | IntegrationExternalMethod | IntegrationEnvMethod

  export type IntegrationMethodID = string

  export type IntegrationOAuthMethod = {
    id: IntegrationMethodID
    type: "oauth"
    label: string
    form?: FormFields
  }

  export type IntegrationUpdated = _Event1<"integration.updated", unknown>

  export type JobCodeMode = {
    kind: "codemode"
    id: string
    sessionID: SessionID
    status: JobStatus
    title?: string
    time: JobTime
    progress?: JobProgress
  }

  export type JobImage = {
    kind: "image"
    id: string
    sessionID: SessionID
    status: JobStatus
    title?: string
    time: JobTime
    progress?: JobProgress
    path: string
    model: string
  }

  export type JobInfo = JobShell | JobSubagent | JobImage | JobVideo | JobCodeMode

  export type JobProgress = {
    progress?: number
    total?: number
    message?: string
    phase?: string
    etaSeconds?: number
    previews?: string[]
  }

  export type JobShell = {
    kind: "shell"
    id: string
    sessionID: SessionID
    status: JobStatus
    title?: string
    time: JobTime
    progress?: JobProgress
    shellID: string
    command: string
    persistent?: boolean
  }

  export type JobStatus = "running" | "completed" | "error" | "cancelled"

  export type JobSubagent = {
    kind: "subagent"
    id: string
    sessionID: SessionID
    status: JobStatus
    title?: string
    time: JobTime
    progress?: JobProgress
    childSessionID: SessionID
    agent: string
    description: string
  }

  export type JobTime = {
    started: number
    completed?: number
  }

  export type JobVideo = {
    kind: "video"
    id: string
    sessionID: SessionID
    status: JobStatus
    title?: string
    time: JobTime
    progress?: JobProgress
    path: string
  }

  export type LocationPublicInfo = {
    directory: AbsolutePath
    project: {
      id: ProjectID
      directory: AbsolutePath
      canonical: AbsolutePath
    }
  }

  export type LocationPublicRef = {
    directory: AbsolutePath
  }

  export type LocationShutdown = _Event1<"location.shutdown", unknown>

  export type MachineRefusal = {
    type: "protocol-mismatch"
    worker: number
    server: number
  } | {
    type: "protocol-error"
  }

  export type MachineUpdateMode = "drain" | "force"

  export type MachineUpdateState = "downloading" | "draining" | "restarting" | "up-to-date"

  export type MachineVersion = string

  export type McpAppCallResult = {
    isError: boolean
    content: Array<Record<string, unknown>>
    structuredContent?: unknown
    _meta?: Record<string, unknown>
  }

  export type McpLocalConfigEncoded = {
    type: "local"
    command: string[]
    cwd?: string
    environment?: Record<string, string>
    disabled?: boolean
    codemode?: boolean
    timeout?: {
      startup?: number
      catalog?: number
      execution?: number
    }
    protocol?: McpProtocol
    pool?: boolean
  }

  export type McpOAuthConfigEncoded = {
    client_id?: string
    client_secret?: string
    scope?: string
    callback_port?: number
    redirect_uri?: string
    auth_server_metadata_url?: string
  }

  /** MCP protocol negotiation. "auto" (default) probes for the 2026-07-28 revision and falls back to legacy when the server does not support it. "legacy" opens with the initialize handshake and speaks protocol revisions up to 2025-11-25. "2026-07-28" requires that revision and fails otherwise. */
  export type McpProtocol = "legacy" | "auto" | "2026-07-28"

  export type McpRemoteConfigEncoded = {
    type: "remote"
    url: string
    headers?: Record<string, string>
    oauth?: McpOAuthConfigEncoded | false
    identity?: string
    disabled?: boolean
    codemode?: boolean
    timeout?: {
      startup?: number
      catalog?: number
      execution?: number
    }
    protocol?: McpProtocol
    pool?: boolean
  }

  export type McpResource = {
    server: string
    name: string
    uri: string
    description?: string
    mimeType?: string
  }

  export type McpResourceCatalog = {
    resources: McpResource[]
    templates: McpResourceTemplate[]
  }

  export type McpResourceContent = {
    server: string
    uri: string
    contents: McpResourceContentPart[]
  }

  export type McpResourceContentPart = {
    type: "text"
    uri: string
    text: string
    mimeType?: string
    _meta?: Record<string, unknown>
  } | {
    type: "blob"
    uri: string
    blob: string
    mimeType?: string
    _meta?: Record<string, unknown>
  }

  export type McpResourceTemplate = {
    server: string
    name: string
    uriTemplate: string
    description?: string
    mimeType?: string
  }

  export type McpResourcesChanged = _Event1<"mcp.resources.changed", {
    server: string
  }>

  export type McpServer = {
    name: string
    status: McpStatusConnected | McpStatusPending | McpStatusDisabled | McpStatusFailed | McpStatusNeedsAuth
    title?: string
    integrationID?: IntegrationID
  }

  export type McpStatusChanged = _Event1<"mcp.status.changed", {
    server: string
  }>

  export type McpStatusConnected = {
    status: "connected"
  }

  export type McpStatusDisabled = {
    status: "disabled"
  }

  export type McpStatusFailed = {
    status: "failed"
    error: string
  }

  export type McpStatusNeedsAuth = {
    status: "needs_auth"
    error: string
  }

  export type McpStatusPending = {
    status: "pending"
  }

  export type ModelCacheFormat = "anthropic" | "alibaba"

  export type ModelCapabilities = {
    tools: boolean
    freeform?: ToolFreeformFormat[]
    input: string[]
    output: string[]
    temperature?: boolean
  }

  export type ModelCompatibility = {
    reasoningField?: ModelReasoningField
    requireReasoning?: boolean
    maxTokensField?: ModelMaxTokensField
    requireFinishReason?: boolean
    requireAssistantAfterTool?: boolean
    supportsPromptCacheKey?: boolean
    streamUsage?: boolean
    cacheFormat?: ModelCacheFormat
    requireSignature?: boolean
    supportsThinkingBlockBinding?: boolean
    supportsEffortUpdates?: boolean
    supportsSystemUpdates?: boolean
    supportsToolUpdates?: ModelToolUpdate[]
    mediaInput?: ModelMediaInput
  }

  export type ModelCost = {
    tier?: {
      type: "context"
      size: number
    }
    input: MoneyUSDPerMillionTokens
    output: MoneyUSDPerMillionTokens
    cache: {
      read: MoneyUSDPerMillionTokens
      write: MoneyUSDPerMillionTokens
    }
  }

  export type ModelInfo = {
    id: string
    modelID: string
    providerID: ProviderID
    canonical?: ProviderID
    type?: ModelType
    family?: string
    name: string
    compatibility?: ModelCompatibility
    package?: string
    realtime?: ModelRealtime
    settings?: ModelSettings
    headers?: Record<string, string>
    body?: Record<string, unknown>
    capabilities: ModelCapabilities
    variants: ModelVariant[]
    experimental?: {
      speed?: ModelSpeed
      promotion?: ModelPromotion
      defaultVariant?: string
    }
    time: {
      released: number
    }
    cost: ModelCost[]
    status: "alpha" | "beta" | "deprecated" | "active"
    enabled: boolean
    limit: {
      context: number
      input?: number
      output: number
    }
  }

  export type ModelMaxTokensField = "max_completion_tokens" | "max_tokens"

  export type ModelMediaInput = "assets" | "state" | "root"

  export type ModelPromotion = {
    factor: number
    until: string
  }

  export type ModelRealtime = {
    protocol: string
    transports?: Array<"webrtc" | "websocket">
    auth?: ModelRealtimeAuth
  }

  export type ModelRealtimeAuth = "ephemeral" | "none" | "direct"

  export type ModelReasoningField = "reasoning" | "reasoning_content" | "reasoning_text" | string

  export type ModelRef = {
    id: string
    providerID: ProviderID
    variant?: string
  }

  export type ModelSettings = Record<string, unknown>

  export type ModelSpeed = {
    base: string
    id: string
    faster: boolean
  }

  export type ModelToolUpdate = "add" | "remove" | "replace"

  export type ModelType = "chat" | "decision" | "image" | "video" | "realtime" | "embedding" | "transcription" | "speech" | string

  export type ModelUpdated = _Event1<"model.updated", unknown>

  export type ModelVariant = {
    id: string
    settings?: ModelVariantSettings
    headers?: Record<string, string>
    body?: Record<string, unknown>
  }

  export type ModelVariantSettings = Record<string, unknown>

  export type ModelsDevRefreshed = _Event1<"models-dev.refreshed", unknown>

  export type MoneyUSD = number

  export type MoneyUSDPerMillionTokens = number

  export type PairingCode = {
    code: string
    expires_in: number
    id?: string | null
    words?: boolean | null
  }

  export type PairingSession = {
    token: string
  }

  export type PermissionAsked = _Event1<"permission.asked", {
    id: PermissionID
    sessionID: SessionID
    action: string
    resources: string[]
    save?: string[]
    metadata?: Record<string, unknown>
    source?: PermissionSource
    message?: string
  }>

  export type PermissionEffect = "allow" | "deny" | "ask"

  export type PermissionID = string

  export type PermissionReplied = _Event1<"permission.replied", {
    sessionID: SessionID
    requestID: PermissionID
    reply: PermissionReply
  }>

  export type PermissionReply = "once" | "always" | "reject"

  export type PermissionRequest = {
    id: PermissionID
    sessionID: SessionID
    action: string
    resources: string[]
    save?: string[]
    metadata?: Record<string, unknown>
    source?: PermissionSource
    message?: string
  }

  export type PermissionRule = {
    action: string
    resource: string
    effect: PermissionEffect
  }

  export type PermissionRuleset = PermissionRule[]

  export type PermissionSavedID = string

  export type PermissionSavedInfo = {
    id: PermissionSavedID
    projectID: ProjectID
    action: string
    resource: string
    time: {
      created: number
      updated: number
    }
  }

  export type PermissionSource = {
    type: "tool"
    messageID: string
    id: string
  }

  export type PersistentPtyAdded = _Event1<"persistent-pty.added", {
    sessionID: SessionID
    terminal: PersistentPtyInfo
  }>

  export type PersistentPtyHandoff = {
    directory: string
    instanceID: string
    ticket: string
    expiresAt: number | "Infinity" | "-Infinity" | "NaN"
  }

  export type PersistentPtyInfo = {
    id: PtyID
    title: string
    command: string
    args: string[]
    cwd: string
    status: "running" | "exited"
    pid: number
    exitCode?: number
    sessionID: SessionID
    userTitle: string | null
    foregroundProcess: string | null
    size: {
      cols: number
      rows: number
    }
    output: {
      head: number
      tail: number
    }
  }

  export type PersistentPtyReadResult = {
    ptyID: PtyID
    title: string
    cwd: string
    foregroundProcess: string | null
    screen: {
      text: string
      cols: number
      rows: number
      cursor: {
        x: number
        y: number
      }
    }
  }

  export type PersistentPtyRemoved = _Event1<"persistent-pty.removed", {
    sessionID: SessionID
    ptyID: PtyID
  }>

  export type PersistentPtySnapshot = {
    info: PersistentPtyInfo
    text: string
    checkpoint: string
    cursor: {
      x: number
      y: number
    }
  }

  export type PersistentPtyUpdated = _Event1<"persistent-pty.updated", {
    sessionID: SessionID
    terminal: PersistentPtyInfo
  }>

  export type PluginFeatures = {
    server?: true
    tui?: true
    rpc?: true
    gui?: true
  }

  export type PluginGuiBundle = {
    directory: string
    manifest: string
    revision: string
    options: Record<string, unknown>
  }

  export type PluginID = string

  export type PluginInfo = {
    id?: PluginID
    source: PluginSource
    features: PluginFeatures
    state: PluginState
  }

  export type PluginSource = {
    type: "builtin"
  } | {
    type: "package"
    target: string
    version?: string
    outdated?: true
    updating?: true
  } | {
    type: "local"
    path: string
  } | {
    type: "sdk"
  }

  export type PluginState = {
    status: "active"
  } | {
    status: "failed"
    error: string
    ref?: string
  }

  export type PluginUpdated = _Event1<"plugin.updated", unknown>

  export type Project = {
    id: ProjectID
    canonical: AbsolutePath
    vcs?: ProjectVcs
    name?: string
    icon?: ProjectIcon
    commands?: ProjectCommands
    time: ProjectTime
    sandboxes: string[]
  }

  export type ProjectCommands = {
    start?: string
  }

  export type ProjectID = string

  export type ProjectIcon = {
    url?: string
    override?: string
    color?: string
  }

  export type ProjectTime = {
    created: number
    updated: number
    active: number
    archived?: number
  }

  export type ProjectUpdated = _Event1<"project.updated", {
    id: ProjectID
    canonical: AbsolutePath
    vcs?: ProjectVcs
    name?: string
    icon?: ProjectIcon
    commands?: ProjectCommands
    time: ProjectTime
    sandboxes: string[]
  }>

  export type ProjectVcs = string

  /** An agent @-mentioned in the prompt, such as @explore, to suggest the model use it. Only the @name in text reaches the model; this records which agent it names and doesn't change the session's own agent. */
  export type PromptAgentAttachment = {
    name: string
    mention?: PromptMention
  }

  export type PromptBase64 = string

  export type PromptFileAttachment = {
    data: PromptBase64
    mime: string
    source: PromptFileSource
    name?: string
    description?: string
    mention?: PromptMention
  }

  export type PromptFileSource = {
    type: "inline"
  } | {
    type: "uri"
    uri: string
  }

  export type PromptInputFileAttachment = {
    uri: string
    source?: PromptFileSource
    name?: string
    description?: string
    mention?: PromptMention
  }

  export type PromptInputSkillAttachment = {
    id: SkillID
    mention?: PromptMention
  }

  export type PromptMention = {
    start: number
    end: number
    text: string
  }

  export type PromptSkillAttachment = {
    id: SkillID
    name: SkillName
    text?: string
    mention?: PromptMention
  }

  export type ProviderCompatibility = {
    reasoningField?: ModelReasoningField
    requireReasoning?: boolean
    maxTokensField?: ModelMaxTokensField
    requireFinishReason?: boolean
    requireAssistantAfterTool?: boolean
    supportsPromptCacheKey?: boolean
    streamUsage?: boolean
    cacheFormat?: ModelCacheFormat
    requireSignature?: boolean
    mediaInput?: ModelMediaInput
  }

  export type ProviderID = string

  export type ProviderInfo = {
    id: ProviderID
    canonical?: ProviderID
    integrationID?: IntegrationID
    name: string
    activation: "auto" | "enabled" | "disabled"
    package: string
    compatibility?: ProviderCompatibility
    settings?: ProviderSettings
    headers?: Record<string, string>
    body?: Record<string, unknown>
    experimental?: {
      identity?: string
    }
  }

  export type ProviderRequest = {
    settings: ProviderSettings
    headers: Record<string, string>
    body: Record<string, unknown>
  }

  export type ProviderSettings = Record<string, unknown>

  export type ProviderUpdated = _Event1<"provider.updated", unknown>

  export type Pty = {
    id: PtyID
    title: string
    command: string
    args: string[]
    cwd: string
    status: "running" | "exited"
    pid: number
    exitCode?: number
  }

  export type PtyCreated = _Event1<"pty.created", {
    info: Pty
  }>

  export type PtyDeleted = _Event1<"pty.deleted", {
    id: PtyID
  }>

  export type PtyExited = _Event1<"pty.exited", {
    id: PtyID
    exitCode: number
  }>

  export type PtyID = string

  export type PtyTicketConnectToken = {
    ticket: string
    expires_in: number
  }

  export type PtyUpdated = _Event1<"pty.updated", {
    info: Pty
  }>

  export type PushBell = {
    level: PushLevel
    until?: number
  }

  export type PushDevice = {
    id: PushDeviceID
    name: string
    platform: PushPlatform
    expiresAt: number
    settings: PushDeviceSettings
    paused: boolean
    sessions: Record<string, PushBell>
    time: {
      created: number
      updated: number
    }
  }

  /** A lowercase canonical UUID chosen by the phone */
  export type PushDeviceID = string

  export type PushDeviceSettings = {
    default: PushLevel
  }

  export type PushInfo = {
    settings: PushSettings
    devices: PushDevice[]
    sessions: Record<string, PushBell>
  }

  export type PushLevel = "all" | "attention" | "none"

  export type PushPlatform = "android" | "ios"

  export type PushRegistered = {
    publicKey: string
  }

  export type PushSettings = {
    paused: boolean
    until?: number
  }

  export type ReferenceGitSource = {
    type: "git"
    repository: string
    branch?: string
  }

  export type ReferenceInfo = {
    name: string
    path: AbsolutePath
    description?: string
    hidden?: boolean
    source: ReferenceSource
  }

  export type ReferenceLocalSource = {
    type: "local"
    path: AbsolutePath
  }

  export type ReferenceSource = ReferenceLocalSource | ReferenceGitSource

  export type ReferenceUpdated = _Event1<"reference.updated", unknown>

  export type RelativePath = string

  export type RpcOutput = {
    output?: unknown
  }

  export type ServerInfo = {
    version: string
    pid: number
    hostname?: string | null
    urls: string[]
    paths: {
      tmp: string
    }
    capabilities?: {
      persistentPty?: boolean | null
      devices?: {
        management?: boolean | null
        p2pPairing?: boolean | null
        relays?: string[] | null
      } | null
    } | null
    relays?: string[] | null
  }

  export type SessionAgentSelected = _Event2<"session.agent.selected", {
    sessionID: SessionID
    agent: AgentID
    previous?: AgentID
  }>

  export type SessionArchived = _Event2<"session.archived", {
    sessionID: SessionID
  }>

  export type SessionAssetAdded = _Event1<"session.asset.added", {
    sessionID: SessionID
    asset: SessionAssetInfo
  }>

  export type SessionAssetCounts = {
    image: number
    video: number
    audio: number
    document: number
  }

  export type SessionAssetInfo = {
    id: string
    sessionID: SessionID
    messageID: SessionMessageID
    callID?: string
    source: SessionAssetSource
    type: SessionAssetType
    mime: string
    name?: string
    key: string
    blobID?: BlobID
    path?: string
    environmentID?: string
    bytes?: number
    size?: BlobSize
    durationMs?: number
    text?: string
    time: SessionAssetTime
  }

  /** Opaque pagination cursor returned as cursor.next in the previous response. */
  export type SessionAssetListCursor = string

  export type SessionAssetListResponse = {
    data: SessionAssetInfo[]
    cursor: {
      next?: SessionAssetListCursor | null
    }
    counts?: SessionAssetCounts | null
  }

  export type SessionAssetRemoved = _Event1<"session.asset.removed", {
    sessionID: SessionID
    assetID: string
  }>

  /** Where it came from: a user attachment (inline, or sent as a path), a tool's output (a file it returned, or a document the read tool read), an image or video generation, a file a finished reply names, or a file the write tool wrote. */
  export type SessionAssetSource = "user" | "tool" | "generated" | "reply" | "written"

  export type SessionAssetTime = {
    created: number
    updated: number
  }

  /** document is a PDF, office, iWork, OpenDocument, EPUB, RTF or ZIP file. Text files, as Markdown, plain text and code, are not assets. */
  export type SessionAssetType = "image" | "video" | "audio" | "document"

  export type SessionAssetUpdated = _Event1<"session.asset.updated", {
    sessionID: SessionID
    asset: SessionAssetInfo
  }>

  export type SessionCompactionDelta = _Event1<"session.compaction.delta", {
    sessionID: SessionID
    text: string
  }>

  export type SessionCompactionEnded = _Event2<"session.compaction.ended", {
    sessionID: SessionID
    reason: "auto" | "manual"
    model?: ModelRef
    credentialID?: CredentialID
    native?: SessionMessageNative
    text: string
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
  }>

  export type SessionCompactionFailed = _Event2<"session.compaction.failed", {
    sessionID: SessionID
    reason: "auto" | "manual"
    error: SessionStructuredError
    inputID?: SessionMessageID
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
  }>

  export type SessionCompactionStarted = _Event2<"session.compaction.started", {
    sessionID: SessionID
    reason: "auto" | "manual"
    inputID?: SessionMessageID
  }>

  export type SessionContextUsageBucket = {
    id: SessionContextUsageBucketID
    tokens: number
    count: number
    items: SessionContextUsageBucketItem[]
    inTok?: number
    outTok?: number
  }

  export type SessionContextUsageBucketID = "codemode" | "files" | "shell" | "agents" | "media" | "compaction" | "notices" | "skills" | "agents_global" | "agents_local" | "mcp" | "cm_catalog" | "baseline" | "reasoning" | "chat"

  export type SessionContextUsageBucketItem = {
    id: string
    label: string
    tokens: number
    chars: number
    ref?: SessionContextUsageItemRef
    inTok?: number
    outTok?: number
  }

  export type SessionContextUsageCache = {
    last: SessionContextUsageCacheTokens
    session: SessionContextUsageCacheTokens
    misses: number
  }

  export type SessionContextUsageCacheTokens = {
    input: number
    cacheRead: number
    cacheWrite: number
  }

  export type SessionContextUsageInfo = {
    sessionID: SessionID
    throughSeq: number
    compacted: boolean
    compactionCount: number
    estimatedTotal: number
    window: SessionContextUsageWindow
    cache: SessionContextUsageCache
    media: SessionContextUsageMedia
    prompt: SessionContextUsagePrompt
    buckets: SessionContextUsageBucket[]
    steps: SessionContextUsageStep[]
  }

  export type SessionContextUsageItemRef = {
    kind: SessionContextUsageItemRefKind
    source?: string
    messageID?: SessionMessageID
    partID?: string
    index?: number
    name?: string
    toolName?: string
  }

  export type SessionContextUsageItemRefKind = "system" | "tools" | "instruction" | "message" | "part" | "compaction"

  export type SessionContextUsageMedia = {
    count: number
    bytes: number
    dims?: SessionContextUsageMediaDim[]
  }

  export type SessionContextUsageMediaDim = {
    width: number
    height: number
    mime: string
  }

  export type SessionContextUsagePrompt = {
    source: SessionContextUsagePromptSource
    system: SessionContextUsagePromptPart[]
    tools: SessionContextUsagePromptPart[]
  }

  export type SessionContextUsagePromptPart = {
    label: string
    source: string
    chars: number
    tokens: number
    text?: string
  }

  export type SessionContextUsagePromptSource = "live" | "estimated"

  export type SessionContextUsageRawInfo = {
    sessionID: SessionID
    throughSeq: number
    source: SessionContextUsagePromptSource
    model?: ModelRef
    measuredPrompt: number
    parts: SessionContextUsageRawPart[]
  }

  export type SessionContextUsageRawPart = {
    index: number
    slot: SessionContextUsageRawSlot
    wire: string
    role: SessionContextUsageRawRole
    category: SessionContextUsageBucketID
    title: string
    chars: number
    tokens: number
    offsetTokens: number
    meta?: string
    ref?: SessionContextUsageItemRef
    text?: string
  }

  export type SessionContextUsageRawRole = "system" | "tools" | "user" | "assistant" | "tool"

  export type SessionContextUsageRawSlot = "system" | "tools" | "messages"

  export type SessionContextUsageStep = {
    seq: number
    messageID: SessionMessageID
    prompt: number
    input: number
    output: number
    reasoning: number
    cacheRead: number
    cacheWrite: number
    delta: number
    primary?: SessionContextUsageBucketID
    label: string
  }

  export type SessionContextUsageWindow = {
    measured: number
    limit: number
    compactionTrigger?: number
    reserve?: number
    lastOutput: number
    lastReasoning: number
    model?: ModelRef
  }

  export type SessionCreated = _Event2<"session.created", {
    sessionID: SessionID
    projectID: ProjectID
    location: ApiLocationRef
    subpath?: RelativePath
    parentID?: SessionID
    slug: string
    title?: string
    agent?: AgentID
    model?: ModelRef
    metadata?: SessionMetadata
    permissions?: PermissionRuleset
    version: string
  }>

  export type SessionDeleted = _Event3<"session.deleted", {
    sessionID: SessionID
  }>

  export type SessionExecutionFailed = _Event2<"session.execution.failed", {
    sessionID: SessionID
    error: SessionStructuredError
  }>

  export type SessionExecutionInterrupted = _Event2<"session.execution.interrupted", {
    sessionID: SessionID
    reason: "user" | "shutdown" | "superseded" | "inactivity"
  }>

  export type SessionExecutionStarted = _Event2<"session.execution.started", {
    sessionID: SessionID
  }>

  export type SessionExecutionSucceeded = _Event2<"session.execution.succeeded", {
    sessionID: SessionID
  }>

  export type SessionForkBoundary = {
    type: "before"
    messageID: SessionMessageID
  } | {
    type: "through"
    messageID: SessionMessageID
  }

  export type SessionForked = _Event3<"session.forked", {
    sessionID: SessionID
    parentID: SessionID
    boundary: SessionForkBoundary
    instructions?: Record<string, unknown>
    instructionEntries?: InstructionEntrySnapshot
  }>

  export type SessionID = string

  export type SessionIdle = _Event1<"session.idle", {
    sessionID: SessionID
  }>

  export type SessionInboxCancelled = _Event2<"session.inbox.cancelled", {
    sessionID: SessionID
    inboxID: SessionMessageID
  }>

  export type SessionInboxCompaction = {
    id: SessionMessageID
    sessionID: SessionID
    time: {
      created: number
    }
    type: "compaction"
    payload: SessionInboxCompactionPayload
    delivery: SessionInboxDelivery
  }

  export type SessionInboxCompactionPayload = unknown

  export type SessionInboxDelivered = _Event2<"session.inbox.delivered", {
    sessionID: SessionID
    inboxID: SessionMessageID
  }>

  /** steer delivers before the agent's next model call, even mid-work. queue waits until the agent finishes its current work, then delivers one queued item at a time. Sending defaults to steer. */
  export type SessionInboxDelivery = "steer" | "queue"

  export type SessionInboxDeliveryChanged = _Event2<"session.inbox.delivery.changed", {
    sessionID: SessionID
    inboxID: SessionMessageID
    delivery: SessionInboxDelivery
  }>

  export type SessionInboxEnqueued = _Event2<"session.inbox.enqueued", {
    sessionID: SessionID
    inboxID: SessionMessageID
    item: SessionInboxItem
  }>

  export type SessionInboxInfo = SessionInboxUser | SessionInboxSynthetic | SessionInboxCompaction | SessionInboxMove

  export type SessionInboxItem = {
    type: "user"
    payload: SessionInboxUserPayload
    delivery: SessionInboxDelivery
  } | {
    type: "synthetic"
    payload: SessionInboxSyntheticPayload
    delivery: SessionInboxDelivery
  } | {
    type: "compaction"
    payload: SessionInboxCompactionPayload
    delivery: SessionInboxDelivery
  } | {
    type: "move"
    payload: SessionInboxMovePayload1
    delivery: SessionInboxDelivery
  }

  export type SessionInboxMove = {
    id: SessionMessageID
    sessionID: SessionID
    time: {
      created: number
    }
    type: "move"
    delivery: SessionInboxDelivery
    payload: SessionInboxMovePayload
  }

  export type SessionInboxMovePayload = {
    projectID: ProjectID
    subpath?: RelativePath
    location: LocationPublicRef
  }

  export type SessionInboxMovePayload1 = {
    location: ApiLocationRef
    projectID: ProjectID
    subpath?: RelativePath
  }

  export type SessionInboxSynthetic = {
    id: SessionMessageID
    sessionID: SessionID
    time: {
      created: number
    }
    type: "synthetic"
    payload: SessionInboxSyntheticPayload
    delivery: SessionInboxDelivery
  }

  export type SessionInboxSyntheticPayload = {
    text: string
    description?: string
    metadata?: Record<string, unknown>
  }

  export type SessionInboxUser = {
    id: SessionMessageID
    sessionID: SessionID
    time: {
      created: number
    }
    type: "user"
    payload: SessionInboxUserPayload
    delivery: SessionInboxDelivery
  }

  export type SessionInboxUserPayload = {
    text: string
    files?: PromptFileAttachment[]
    agents?: PromptAgentAttachment[]
    skills?: PromptSkillAttachment[]
    metadata?: Record<string, unknown>
  }

  export type SessionInfo = {
    id: SessionID
    parentID?: SessionID
    fork?: {
      sessionID: SessionID
      boundary: SessionForkBoundary
    }
    projectID: ProjectID
    agent?: AgentID
    model?: ModelRef
    cost: MoneyUSD
    tokens: TokenUsageInfo
    outcome?: "succeeded" | "failed" | "interrupted"
    time: {
      created: number
      updated: number
      busy?: number
      idle?: number
      viewed?: number
      archived?: number
    }
    title?: string
    subpath?: RelativePath
    metadata?: SessionMetadata
    permissions?: PermissionRuleset
    revert?: SessionRevert
    location: LocationPublicRef
  }

  export type SessionInstructionsUpdated = _Event3<"session.instructions.updated", {
    sessionID: SessionID
    delta: Record<string, InstructionHash | "removed">
    text?: string
  }>

  export type SessionInterruptResponse = {
    interrupted: boolean
  }

  export type SessionMessageAgentSelected = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "agent-switched"
    agent: AgentID
    previous?: AgentID
  }

  export type SessionMessageAssistant = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
      firstToken?: number
      streamed?: number
      completed?: number
    }
    type: "assistant"
    agent: AgentID
    model: ModelRef
    credentialID?: CredentialID
    content: Array<SessionMessageAssistantText | SessionMessageAssistantReasoning | SessionMessageAssistantTool>
    snapshot?: {
      start?: SnapshotID
      end?: SnapshotID
      files?: RelativePath[]
    }
    finish?: "stop" | "length" | "tool-calls" | "content-filter" | "error" | "unknown"
    rawFinish?: string
    native?: SessionMessageNative
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
    error?: SessionStructuredError
    retry?: SessionMessageAssistantRetry
  }

  export type SessionMessageAssistantReasoning = {
    type: "reasoning"
    text: string
    native?: SessionMessageNative
    time?: {
      created: number
      completed?: number
    }
  }

  export type SessionMessageAssistantRetry = {
    attempt: number
    at: number
    error: SessionStructuredError
  }

  export type SessionMessageAssistantText = {
    type: "text"
    text: string
    native?: SessionMessageNative
  }

  export type SessionMessageAssistantTool = {
    type: "tool"
    id: string
    name: string
    executed?: boolean
    native?: SessionMessageNative
    state: SessionMessageToolStateStreaming | SessionMessageToolStateRunning | SessionMessageToolStateCompleted | SessionMessageToolStateError
    time: {
      created: number
      ran?: number
      completed?: number
    }
  }

  export type SessionMessageCompaction = SessionMessageCompactionRunning | SessionMessageCompactionCompleted | SessionMessageCompactionFailed

  export type SessionMessageCompactionCompleted = {
    type: "compaction"
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    status: "completed"
    reason: "auto" | "manual"
    model?: ModelRef
    credentialID?: CredentialID
    native?: SessionMessageNative
    summary: string
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
  }

  export type SessionMessageCompactionFailed = {
    type: "compaction"
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    status: "failed"
    reason: "auto" | "manual"
    error: SessionStructuredError
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
  }

  export type SessionMessageCompactionRunning = {
    type: "compaction"
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    status: "running"
    reason: "auto" | "manual"
    summary: string
  }

  export type SessionMessageID = string

  export type SessionMessageIdle = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "idle"
    outcome: "succeeded" | "failed" | "interrupted"
    error?: SessionStructuredError
  }

  export type SessionMessageInfo = SessionMessageAgentSelected | SessionMessageModelSelected | SessionMessageLocationSwitched | SessionMessageUser | SessionMessageSynthetic | SessionMessageSystem | SessionMessageSkill | SessionMessageShell | SessionMessageAssistant | SessionMessageCompaction | SessionMessageIdle

  export type SessionMessageLocationSwitched = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "location-switched"
    projectID?: ProjectID
    subpath?: RelativePath
    location: LocationPublicRef
    previous?: {
      location: LocationPublicRef
      projectID?: ProjectID
      subpath?: RelativePath
    } | null
  }

  export type SessionMessageModelSelected = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "model-switched"
    model: ModelRef
    previous?: ModelRef
  }

  export type SessionMessageNative = Record<string, unknown>

  export type SessionMessageShell = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
      completed?: number
    }
    type: "shell"
    shellID: ShellID
    command: string
    status: "running" | "exited" | "timeout" | "killed"
    exit?: number | "Infinity" | "-Infinity" | "NaN"
    output?: {
      output: string
      cursor: number
      size: number
      truncated: boolean
    }
  }

  export type SessionMessageSkill = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "skill"
    skill: SkillID
    name: SkillName
    text: string
  }

  export type SessionMessageSynthetic = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    text: string
    description?: string
    type: "synthetic"
  }

  export type SessionMessageSystem = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    type: "system"
    text: string
    description?: string
  }

  export type SessionMessageToolStateCompleted = {
    status: "completed"
    input: Record<string, unknown>
    content: [ToolContent, ...ToolContent[]]
    metadata?: Record<string, unknown>
  }

  export type SessionMessageToolStateError = {
    status: "error"
    input: Record<string, unknown>
    error: SessionStructuredError
    content?: [ToolContent, ...ToolContent[]]
    metadata?: Record<string, unknown>
  }

  export type SessionMessageToolStateRunning = {
    status: "running"
    input: Record<string, unknown>
    metadata: Record<string, unknown>
    data?: unknown
  }

  export type SessionMessageToolStateStreaming = {
    status: "streaming"
    input: string
  }

  export type SessionMessageUser = {
    id: SessionMessageID
    metadata?: Record<string, unknown>
    time: {
      created: number
    }
    text: string
    files?: PromptFileAttachment[]
    agents?: PromptAgentAttachment[]
    skills?: PromptSkillAttachment[]
    type: "user"
  }

  export type SessionMessagesResponse = {
    data: SessionMessageInfo[]
    cursor: {
      previous?: string | null
      next?: string | null
    }
  }

  export type SessionMetadata = Record<string, unknown>

  export type SessionMetadataUpdated = _Event2<"session.metadata.updated", {
    sessionID: SessionID
    metadata: SessionMetadata
  }>

  export type SessionModelSelected = _Event2<"session.model.selected", {
    sessionID: SessionID
    model: ModelRef
    previous?: ModelRef
  }>

  export type SessionMoved = _Event2<"session.moved", {
    sessionID: SessionID
    location: ApiLocationRef
    projectID: ProjectID
    subpath?: RelativePath
  }>

  export type SessionPermissions = _Event2<"session.permissions", {
    sessionID: SessionID
    permissions: PermissionRuleset
  }>

  export type SessionReasoningDelta = _Event1<"session.reasoning.delta", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
    delta: string
  }>

  export type SessionReasoningEnded = _Event2<"session.reasoning.ended", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
    text: string
    native?: SessionMessageNative
  }>

  export type SessionReasoningStarted = _Event2<"session.reasoning.started", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
    native?: SessionMessageNative
  }>

  export type SessionRenamed = _Event2<"session.renamed", {
    sessionID: SessionID
    title: string
  }>

  export type SessionRetryScheduled = _Event2<"session.retry.scheduled", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    attempt: number
    at: number
    error: SessionStructuredError
  }>

  export type SessionRevert = {
    messageID: SessionMessageID
    partID?: string
    snapshot?: SnapshotID
    files?: FileDiffInfo[]
  }

  export type SessionRevertCleared = _Event2<"session.revert.cleared", {
    sessionID: SessionID
  }>

  export type SessionRevertCommitted = _Event2<"session.revert.committed", {
    sessionID: SessionID
    to: SessionMessageID
  }>

  export type SessionRevertStaged = _Event2<"session.revert.staged", {
    sessionID: SessionID
    revert: SessionRevert
  }>

  export type SessionShellEnded = _Event2<"session.shell.ended", {
    sessionID: SessionID
    shell: ShellInfo
    output: {
      output: string
      cursor: number
      size: number
      truncated: boolean
    }
  }>

  export type SessionShellStarted = _Event2<"session.shell.started", {
    sessionID: SessionID
    shell: ShellInfo
  }>

  export type SessionSkillActivated = _Event2<"session.skill.activated", {
    sessionID: SessionID
    id: SkillID
    name: SkillName
    text: string
  }>

  export type SessionStatsActivity = {
    date: string
    steps: number
  }

  export type SessionStatsInfo = {
    range: {
      from: number
      to: number
    }
    sessions: number
    subagents: number
    prompts: number
    steps: number
    tokens: TokenUsageInfo
    cost: MoneyUSD
    tools: SessionStatsTools
    activeDays: number
    streak: number
    activity: SessionStatsActivity[]
    models: SessionStatsModelUsage[]
  }

  export type SessionStatsModelUsage = {
    model: ModelRef
    steps: number
    tokens: TokenUsageInfo
    cost: MoneyUSD
  }

  export type SessionStatsToolTotals = {
    calls: number
    succeeded: number
    failed: number
    unfinished: number
  }

  export type SessionStatsToolUsage = {
    name: string
    calls: number
    succeeded: number
    failed: number
    unfinished: number
    durationP50?: number
  }

  export type SessionStatsTools = {
    mode: "none"
  } | {
    mode: "summary"
    totals: SessionStatsToolTotals
  } | {
    mode: "detail"
    totals: SessionStatsToolTotals
    usage: SessionStatsToolUsage[]
  }

  export type SessionStatusUpdated = _Event1<"session.status", {
    sessionID: SessionID
    status: ApiSessionStatus
  }>

  export type SessionStepEnded = _Event2<"session.step.ended", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    finish: "stop" | "length" | "tool-calls" | "content-filter" | "error" | "unknown"
    rawFinish?: string
    native?: SessionMessageNative
    cost: MoneyUSD
    tokens: TokenUsageInfo
    snapshot?: SnapshotID
    files?: RelativePath[]
  }>

  export type SessionStepFailed = _Event2<"session.step.failed", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    error: SessionStructuredError
    finish?: "content-filter"
    rawFinish?: string
    native?: SessionMessageNative
    cost?: MoneyUSD
    tokens?: TokenUsageInfo
    snapshot?: SnapshotID
    files?: RelativePath[]
  }>

  export type SessionStepFirstToken = _Event2<"session.step.first-token", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
  }>

  export type SessionStepStarted = _Event2<"session.step.started", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    agent: AgentID
    model: ModelRef
    credentialID?: CredentialID
    snapshot?: SnapshotID
    started: number
  }>

  export type SessionStepStreamed = _Event2<"session.step.streamed", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
  }>

  export type SessionStructuredError = {
    type: string
    message: string
    status?: number
    response?: {
      body: string
    }
    retryAfterMs?: number
  }

  export type SessionSynthetic = _Event2<"session.synthetic", {
    sessionID: SessionID
    text: string
    description?: string
    metadata?: Record<string, unknown>
  }>

  export type SessionTextDelta = _Event1<"session.text.delta", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
    delta: string
  }>

  export type SessionTextEnded = _Event2<"session.text.ended", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
    text: string
    native?: SessionMessageNative
  }>

  export type SessionTextStarted = _Event2<"session.text.started", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    ordinal: number
  }>

  export type SessionToolCalled = _Event2<"session.tool.called", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    input: Record<string, unknown>
    executed: boolean
    native?: SessionMessageNative
  }>

  export type SessionToolDurable = _Event2<"session.tool.durable", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    data: unknown
  }>

  export type SessionToolFailed = _Event3<"session.tool.failed", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    error: SessionStructuredError
    content?: [ToolContent, ...ToolContent[]]
    metadata?: Record<string, unknown>
    executed: boolean
    native?: SessionMessageNative
  }>

  export type SessionToolInputDelta = _Event1<"session.tool.input.delta", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    delta: string
  }>

  export type SessionToolInputEnded = _Event2<"session.tool.input.ended", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    text: string
  }>

  export type SessionToolInputStarted = _Event2<"session.tool.input.started", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    name: string
  }>

  export type SessionToolProgress = _Event1<"session.tool.progress", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    metadata: Record<string, unknown>
  }>

  export type SessionToolSuccess = _Event3<"session.tool.success", {
    sessionID: SessionID
    assistantMessageID: SessionMessageID
    id: string
    content: [ToolContent, ...ToolContent[]]
    metadata?: Record<string, unknown>
    executed: boolean
    native?: SessionMessageNative
  }>

  export type SessionTransferData = {
    info: SessionInfo
    messages: SessionMessageInfo[]
  }

  export type SessionUnarchived = _Event2<"session.unarchived", {
    sessionID: SessionID
  }>

  export type SessionUsageUpdated = _Event1<"session.usage.updated", {
    sessionID: SessionID
    cost: MoneyUSD
    tokens: TokenUsageInfo
  }>

  export type SessionViewed = _Event2<"session.viewed", {
    sessionID: SessionID
    idle: number
  }>

  /** Opaque pagination cursor returned as cursor.previous or cursor.next in the previous response. */
  export type SessionsCursor = string

  export type SessionsResponse = {
    data: SessionInfo[]
    cursor: {
      previous?: SessionsCursor | null
      next?: SessionsCursor | null
    }
  }

  export type ShellCreated = _Event1<"shell.created", {
    info: ShellInfo
  }>

  export type ShellDeleted = _Event1<"shell.deleted", {
    id: ShellID
  }>

  export type ShellExited = _Event1<"shell.exited", {
    id: ShellID
    exit?: number
    status: "running" | "exited" | "timeout" | "killed"
  }>

  export type ShellID = string

  export type ShellInfo = {
    id: ShellID
    status: "running" | "exited" | "timeout" | "killed"
    command: string
    cwd: string
    shell: string
    file: string
    pid?: number
    exit?: number
    signal?: string
    metadata: Record<string, unknown>
    time: {
      started: number
      completed?: number
    }
  }

  export type SkillID = string

  export type SkillInfo = {
    id: SkillID
    name: SkillName
    description?: string
    autoinvoke?: boolean
    path: AbsolutePath
    content: string
  }

  export type SkillName = string

  export type SkillUpdated = _Event1<"skill.updated", unknown>

  export type SnapshotID = string

  export type SpaceChange = {
    space: SpaceName
    key: SpaceKey
    value: SpaceValue | null
  }

  /** Covers this write and every change of the space before it. */
  export type SpaceCursor = string

  export type SpaceCursor1 = string

  /** Covers every change up to this page; save it to subscribe or sync from. */
  export type SpaceCursor2 = string

  export type SpaceDelta = {
    type: "delta"
    space: SpaceName
    epoch: SpaceEpoch
    revision: SpaceRevision
    entries: SpaceEntry[]
    cursor: SpaceCursor2
    next?: SpaceCursor1
    deleted: SpaceKey[]
  }

  export type SpaceEntry = {
    key: SpaceKey
    value: SpaceValue
  }

  export type SpaceEpoch = string

  export type SpaceKey = string

  /** Client-chosen namespace: 1-128 letters, digits, '.', '_' or '-'. */
  export type SpaceName = string

  export type SpacePage = SpaceSnapshot | SpaceDelta

  export type SpaceRevision = number

  export type SpaceSnapshot = {
    type: "snapshot"
    space: SpaceName
    epoch: SpaceEpoch
    revision: SpaceRevision
    entries: SpaceEntry[]
    cursor: SpaceCursor2
    next?: SpaceCursor1
  }

  export type SpaceValue = string

  export type TokenUsageInfo = {
    input: number
    output: number
    reasoning: number
    cache: {
      read: number
      write: number
    }
  }

  export type ToolContent = ToolTextContent | ToolFileContent

  export type ToolFileContent = {
    type: "file"
    uri: string
    mime: string
    name?: string | null
  }

  export type ToolFreeformFormat = "text" | "regex" | "lark"

  export type ToolTextContent = {
    type: "text"
    text: string
  }

  export type TuiCommandExecute = _Event1<"tui.command.execute", {
    command: "session.list" | "session.new" | "session.interrupt" | "session.background" | "session.compact" | "session.page.up" | "session.page.down" | "session.line.up" | "session.line.down" | "session.half.page.up" | "session.half.page.down" | "session.first" | "session.last" | "prompt.clear" | "prompt.submit" | "agent.cycle" | string
  }>

  export type TuiPromptAppend = _Event1<"tui.prompt.append", {
    text: string
  }>

  export type TuiSessionSelect = _Event1<"tui.session.select", {
    sessionID: SessionID
  }>

  export type TuiToastShow = _Event1<"tui.toast.show", {
    title?: string
    message: string
    variant: "info" | "success" | "warning" | "error"
    duration?: number | null
  }>

  export type UsageLimitsBudget = {
    id: string
    limit: MoneyUSD
    spent: MoneyUSD
    scope: "each" | "combined"
    per: "set" | "model"
    coverage: "all" | "models"
    models: UsageLimitsBudgetModel[]
    vendors: string[]
    inputPriceAtLeast?: MoneyUSDPerMillionTokens
    picked: boolean
    shared: boolean
    resetsAt: number
  }

  export type UsageLimitsBudgetModel = {
    providerID: ProviderID
    modelID: string
    name: string
    spent?: MoneyUSD
  }

  export type UsageLimitsGo = {
    rolling: UsageLimitsMeter
    weekly: UsageLimitsMeter
    monthly: UsageLimitsMeter
  }

  export type UsageLimitsInfo = {
    workspace: {
      id: string
      name?: string
      usageURL: string
    }
    go?: UsageLimitsGo
    budgets: UsageLimitsBudget[]
  }

  export type UsageLimitsMeter = {
    percent: number
    limited: boolean
    resetsAt: number
  }

  export type V2Event = LocationShutdown | ModelsDevRefreshed | CredentialUpdated | CredentialSwitched | IntegrationUpdated | ProviderUpdated | ModelUpdated | AgentUpdated | SessionCreated | SessionAgentSelected | SessionModelSelected | SessionMoved | SessionRenamed | SessionMetadataUpdated | SessionPermissions | SessionViewed | SessionArchived | SessionUnarchived | SessionUsageUpdated | SessionDeleted | SessionForked | SessionInboxDelivered | SessionInboxEnqueued | SessionInboxCancelled | SessionInboxDeliveryChanged | SessionExecutionStarted | SessionExecutionSucceeded | SessionExecutionFailed | SessionExecutionInterrupted | SessionInstructionsUpdated | SessionSynthetic | SessionSkillActivated | SessionShellStarted | SessionShellEnded | SessionStepStarted | SessionStepFirstToken | SessionStepStreamed | SessionStepEnded | SessionStepFailed | SessionTextStarted | SessionTextDelta | SessionTextEnded | SessionReasoningStarted | SessionReasoningDelta | SessionReasoningEnded | SessionToolInputStarted | SessionToolInputDelta | SessionToolInputEnded | SessionToolCalled | SessionToolDurable | SessionToolProgress | SessionToolSuccess | SessionToolFailed | SessionRetryScheduled | SessionCompactionStarted | SessionCompactionDelta | SessionCompactionEnded | SessionCompactionFailed | SessionRevertStaged | SessionRevertCleared | SessionRevertCommitted | FilesystemChanged | ReferenceUpdated | PermissionAsked | PermissionReplied | PluginUpdated | ProjectUpdated | WorktreeUpdated | WorktreeResolved | CommandUpdated | ConfigUpdated | SkillUpdated | PtyCreated | PtyUpdated | PtyExited | PtyDeleted | PersistentPtyAdded | PersistentPtyRemoved | PersistentPtyUpdated | ShellCreated | ShellExited | ShellDeleted | ExperimentalJobUpdated | FormCreated | FormReplied | FormCancelled | WebsearchUpdated | ExperimentalPushUpdated | ArtifactUpdated | SessionAssetAdded | SessionAssetUpdated | SessionAssetRemoved | SessionStatusUpdated | SessionIdle | TuiPromptAppend | TuiCommandExecute | TuiToastShow | TuiSessionSelect | InstallationUpdated | InstallationUpdateAvailable | VcsBranchUpdated | McpStatusChanged | McpResourcesChanged | ExperimentalMcpEvent | ExperimentalSpaceResync | ExperimentalSpaceUpdated | ExperimentalSpaceDeleted | V2EventRpc | V2EventServerConnected

  export type V2EventRpc = {
    id: EventID
    created: number
    metadata?: Record<string, unknown> | null
    type: string
    location: LocationPublicRef
    data: Record<string, unknown>
  }

  export type V2EventServerConnected = _Event4<"server.connected", {
    stream?: string | null
  }>

  export type VcsBase = {
    name: string
    ref: string
    source: "reflog" | "default"
  }

  export type VcsBranch = {
    current?: string
    default?: string
  }

  export type VcsBranchList = string[]

  export type VcsBranchUpdated = _Event1<"vcs.branch.updated", {
    branch?: string
  }>

  export type VcsFileStatus = {
    file: string
    additions: number
    deletions: number
    status: "added" | "deleted" | "modified"
  }

  export type VcsInfo = {
    provider?: string
    branch: VcsBranch
  }

  export type VoiceModel = {
    model: string
    name: string
    engine: string
    provider: string
    transports: VoiceTransportType[]
    available: boolean
  }

  export type VoiceTransport = VoiceWebRTCTransport | VoiceWebSocketTransport

  export type VoiceTransportInput = VoiceWebRTCTransportInput | VoiceWebSocketTransportInput

  export type VoiceTransportType = "webrtc" | "websocket"

  export type VoiceWebRTCTransport = {
    type: "webrtc"
    sdp: string
  }

  export type VoiceWebRTCTransportInput = {
    type: "webrtc"
    sdp: string
    dcid?: number | "Infinity" | "-Infinity" | "NaN" | null
  }

  export type VoiceWebSocketTransport = {
    type: "websocket"
    url: string
    token: string
    expiresAt: number
  }

  export type VoiceWebSocketTransportInput = {
    type: "websocket"
  }

  export type WebSearchID = string

  export type WebSearchProvider = {
    id: WebSearchID
    name: string
  }

  export type WebSearchResponseEncoded = {
    providerID: WebSearchID
    results: WebSearchResult[]
  }

  export type WebSearchResult = {
    url: string
    title?: string
    content?: string
    time: {
      published?: number
    }
  }

  export type WebsearchUpdated = _Event1<"websearch.updated", unknown>

  export type WorkspaceID = string

  export type WorktreeDirectory = {
    directory: AbsolutePath
    strategy?: string
  }

  export type WorktreeInfo = {
    directory: AbsolutePath
  }

  export type WorktreeList = WorktreeDirectory[]

  export type WorktreeResolved = _Event2<"worktree.resolved", {
    projectID: ProjectID
    directory: AbsolutePath
    previous: ProjectID
    adopted?: ProjectID[]
  }>

  export type WorktreeUpdated = _Event1<"worktree.updated", {
    projectID: ProjectID
  }>

  // The plugin's objects -------------------------------------------------------------------------------------------

  /** The version a host serves the plugin: its major, its minor of that major, and its optional features. */
  export interface Abi {
    major: number
    minor: number
    features: string[]
  }

  /** What a render or a view reads; every read of one call sees one store snapshot. */
  export interface Read {
    themeMode(): "dark" | "light"
    color(token: string): Rgba | undefined
    storageGet(key: string): unknown
    session(id: string): Session | undefined
    sessions(): Session[]
    family(id: string): Family
    /**
     * The loaded messages of session `id`, oldest first. They hold no provider replay state: no `native` (a
     * completed compaction's is `{ messages: true }` when the provider kept a window), `snapshot`, `rawFinish` or
     * running tool `data`. A user file the server keeps as a blob (`experimental.media_blob`) holds its
     * `media:<hash>` ref in `data`; `experimental.media.get` reads its bytes.
     */
    messages(id: string): SessionMessageInfo[]
    /** The inbox items of session `id` the server has not delivered yet, oldest first; empty while its inbox is not loaded. */
    pending(id: string): SessionInboxInfo[]
    /** The models of `location`, or where the TUI works; `undefined` while they are not loaded. */
    models(location?: LocationRef): ModelInfo[] | undefined
    /** The providers of `location`, or where the TUI works; `undefined` while they are not loaded. */
    providers(location?: LocationRef): ProviderInfo[] | undefined
    /** The OpenCode Console workspace's usage limits; `undefined` while they are not loaded. */
    limits(): UsageLimitsInfo | undefined
    model(): ModelRef | undefined
    info(): Info
    route(): Route
    interactive(): boolean
    shortcut(name: string): string | undefined
    dialogOpen(key: string): boolean
    /** The pending key sequence, one entry a stroke; empty when none is pending. */
    keymapPending(): KeymapPending[]
    composer(): Composer | undefined
    tabs(): Tab[]
    /** Whether session tabs are on in this TUI. */
    tabsEnabled(): boolean
    theme(): string | undefined
    themes(): string[]
    selection(): string | undefined
    rect(id: string): NodeRect | undefined
    focused(): Focused
    mode(): string | undefined
    mount(): MountId | undefined
    setting(name: string): unknown
    plugins(): PluginEntry[]
    /** The host's version and its optional features. */
    abi(): Abi
    /** Whether the host has optional feature `name` (`FOCUS_INPUT`, `FENCE_NODE`, `IMAGE_BOUNDS`). */
    hasFeature(name: string): boolean
    /** The seconds local time is east of UTC at `at`, in milliseconds since the epoch: it depends on the date. */
    utcOffset(at: number): number
    /** The cells `text` takes in a row and its graphemes, as the host draws it: pad and cut columns by it. */
    measure(text: string): Measure
  }

  /**
   * What a handler acts with: the reads, and effects, which wait until the outermost call returns. A render or a view
   * that calls an effect fails. The waiting calls (`fetch`, `foreground`, `select`, `prompt`, `confirm`,
   * `alert`) return a Promise that settles when the host delivers the answer.
   */
  export interface Host extends Read {
    storageSet(key: string, value: unknown): void
    storageMerge(key: string, fields: Record<string, unknown>): void
    dispatch(name: string, input?: string): void
    /**
     * Enables or disables the plugin's own command `name`, once the call returns: a disabled command binds no key
     * and is in neither the palette nor the slash list.
     */
    setEnabled(name: string, enabled: boolean): void
    toast(toast: Toast): void
    attention(attention: Attention): void
    openRoute(name: string): void
    navigate(route: Route): void
    dialog(dialog: Dialog): void
    copy(text: string, thenAction?: Action): void
    editComposer(edit: ComposerEdit): void
    setTitle(title: string): void
    setVariant(variant?: string | null): boolean
    setModel(provider: string, model: string): void
    editTab(edit: TabEdit): boolean
    clearSelection(): void
    setTheme(name: string): boolean
    setSetting(name: string, value: unknown): void
    scroll(target: Target, verb: Scroll): void
    openPanel(open: OpenPanel): void
    closePanel(surface: string): void
    overlay(overlay: Overlay): void
    closeOverlay(surface: string): void
    focus(id: string): void
    blur(): void
    setMode(mode?: string | null): void
    releaseKeys(): void
    /**
     * Waits for the reply: resolves to its body (`undefined` without one), or rejects with a `HostError` or
     * `AbortError`.
     */
    fetch(fetch: Fetch): Promise<unknown>
    /**
     * Waits until the program exits: resolves to its exit code (`undefined` when a signal ended it, which
     * `signal` names), or rejects with why it did not start.
     */
    foreground(program: Foreground): Promise<{ code?: number; signal?: string }>
    /** Shows a select and waits: resolves to the value of the option picked, or `undefined` when closed without one. */
    select(select: SelectSpec): Promise<string | undefined>
    /** Shows a one-line prompt and waits: resolves to the text entered, or `undefined` when closed without one. */
    prompt(prompt: PromptSpec): Promise<string | undefined>
    /** Shows a confirm and waits: resolves to `true` or `false`, or `undefined` when closed without an answer. */
    confirm(confirm: ConfirmSpec): Promise<boolean | undefined>
    /** Shows an alert and waits until it closed. */
    alert(alert: AlertSpec): Promise<void>
  }

  /** A select as `host.select` shows it: the contract's `Select` without its `action`. */
  export type SelectSpec = Omit<Select, "action">

  /** A prompt as `host.prompt` shows it. */
  export type PromptSpec = {
    title: string
    placeholder?: string | null
    value?: string | null
    description?: string | null
  }

  /** A confirm as `host.confirm` shows it: the contract's `Confirm` without its `action`. */
  export type ConfirmSpec = Omit<Confirm, "action">

  /** An alert as `host.alert` shows it: the contract's `Alert` without its `action`. */
  export type AlertSpec = Omit<Alert, "action">

  /** A surface's view: what it reads, its input, and a memo that keeps a subtree while its value stays. */
  export interface View {
    readonly read: Read
    readonly input: SurfaceInput
    memo(key: string, value: unknown, build: (view: View) => Node): Node
  }

  /** Where a slot claim goes; `kind` is `"append"` when left out. */
  export type At = {
    kind?: SlotKind
    path: string
  }

  /** A command; only `name` is needed, the rest are the contract's defaults. */
  export type CommandSpec = {
    name: string
    title?: string
    palette?: boolean
    group?: string | null
    slash?: string | null
    keybind?: string | null
    description?: string | null
    arguments?: boolean
    scope?: Scope
    aliases?: string[]
    enabled?: boolean
  }

  /** A surface as `setup.surface` takes it. */
  export type SurfaceSpec = {
    name: string
    place: SurfacePlace
    palette?: boolean
    layers?: Layer[]
    mounts?: boolean
  }

  /**
   * What setup registers on; each method holds only while setup runs. A handler given a `host` (a command's, an
   * event's, a mount's, a layer's or a surface's) may be `async` and wait on the host; a key handler that waits
   * has taken its key. A command that returns `"pass"` declines the key that ran it, which goes on to whatever
   * else takes it. Renders, views, code blocks and `onDispose` are synchronous and cannot wait.
   */
  export interface Setup {
    readonly id: string
    /** The `options` of the plugin's `plugins` entry, decoded. */
    readonly options: unknown
    readonly host: Host
    storageKey(key: string): void
    command(command: CommandSpec, run: (host: Host, input?: string) => "pass" | void | Promise<"pass" | void>): void
    slot(at: At, render: (read: Read, input: SlotInput, changed: Changed) => Render | null | undefined | void): void
    /**
     * Calls `run` as the host mounts the claim registered last at `at` (`true`, before it first renders)
     * and as it unmounts it (`false`).
     */
    onMount(at: At, run: (host: Host, input: SlotInput, mounted: boolean) => void | Promise<void>): void
    route(name: string, render: (read: Read, changed: Changed) => Render | null | undefined | void): void
    onRouteMount(name: string, run: (host: Host, mounted: boolean) => void | Promise<void>): void
    codeBlock(language: string, render: (read: Read, fence: Fence) => Fenced | null | undefined | void): void
    /** `event` is one of the API's events, a union tagged by `type`: `if (event.type === "…")` narrows it. */
    onEvent(types: string[], run: (host: Host, event: V2Event) => void | Promise<void>): void
    onDispose(run: (host: Host) => void): void
    layer(layer: Layer, handler: (host: Host, event: InputEvent) => Handled | void | Promise<Handled | void>): void
    surface(
      surface: SurfaceSpec,
      view: (view: View) => Node,
      handler?: (host: Host, event: InputEvent) => Handled | void | Promise<Handled | void>,
    ): void
  }

  /** The style `span` adds to a span's text. */
  export type SpanStyle = Partial<Omit<Span, "text">>

  /** The fields `text` adds to a text node. */
  export type TextProps = {
    id?: string | null
    fg?: Color | null
    wrap?: Wrap
    truncate?: boolean
    selectable?: boolean
    hover_fg?: Color | null
    layout?: Layout
    on_click?: Click | null
    hover_events?: boolean
  }

  /** The fields `column` and `row` add to a box. */
  export type BoxProps = {
    id?: string | null
    gap?: number
    padding?: [number, number]
    justify?: Justify
    align?: Align
    bg?: Color | null
    layout?: Layout
    on_click?: Click | null
    border?: Border | null
    padding_sides?: Edges | null
    wrap?: boolean
    overflow?: Overflow
    sticky?: Edge | null
    anchor?: Anchor | null
    split?: Split | null
    visible?: boolean
    focusable?: boolean
    pointer?: boolean
    hover?: Color | null
    hover_events?: boolean
  }

  /** The definition returned by `define`, exported as default from a plugin's entry module. */
  export interface PluginDefinition {
    readonly setup: (setup: Setup) => void
  }

  /**
   * The API's operations, by the generated client's names: `await client.session.inbox.list({ sessionID: id })`
   * waits, as `host.fetch` does, and resolves to the operation's output (the reply's `data` where it answers in
   * `data`) or rejects with a `HostError` or `AbortError`.
   */
  export type Client = {
    agent: {
      get: (input: {
        agentID: string
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: AgentInfo
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: AgentInfo[]
      }>
    }
    automation: {
      create: (input: {
        sessionID: SessionID
        name: unknown
        trigger: AutomationTimerTrigger
        action: AutomationActionInput
        expires?: number
      }) => Promise<AutomationInfo>
      get: (input: {
        automationID: string
      }) => Promise<AutomationInfo>
      list: (input?: {
        projectID?: string
        sessionID?: string
        status?: "active" | "paused" | "done"
        limit?: number
        cursor?: string
      }) => Promise<AutomationListResponse>
      pause: (input: {
        automationID: string
      }) => Promise<AutomationInfo>
      remove: (input: {
        automationID: string
      }) => Promise<void>
      resume: (input: {
        automationID: string
      }) => Promise<AutomationInfo>
      run: (input: {
        automationID: string
      }) => Promise<AutomationInfo>
      update: (input: {
        automationID: string
        name?: string
        trigger?: AutomationTimerTrigger
        expires?: number | null
        action?: AutomationActionUpdate
      }) => Promise<AutomationInfo>
    }
    command: {
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: CommandInfo[]
      }>
    }
    config: {
      get: (input?: {
        location?: { directory?: string }
      }) => Promise<ConfigEntry[]>
      shells: (input?: {}) => Promise<ConfigShellOption[]>
    }
    credential: {
      activate: (input: {
        credentialID: string
      }) => Promise<void>
      create: (input: {
        id?: CredentialID
        integrationID: IntegrationID
        label?: string
        value: CredentialValue
        activate?: boolean
      }) => Promise<CredentialEntry>
      list: (input?: {}) => Promise<CredentialEntry[]>
      remove: (input: {
        credentialID: string
      }) => Promise<void>
      update: (input: {
        credentialID: string
        label: string
      }) => Promise<void>
    }
    debug: {
      heapDump: (input?: {
        directory?: string
      }) => Promise<{
        path: string
        pid: number
        memory: {
          rss: number | "Infinity" | "-Infinity" | "NaN"
          heapTotal: number | "Infinity" | "-Infinity" | "NaN"
          heapUsed: number | "Infinity" | "-Infinity" | "NaN"
          external: number | "Infinity" | "-Infinity" | "NaN"
          arrayBuffers: number | "Infinity" | "-Infinity" | "NaN"
        }
      }>
      location: {
        evict: (input?: {
          location?: { directory?: string }
        }) => Promise<void>
        list: (input?: {}) => Promise<LocationPublicRef[]>
      }
    }
    event: {
      subscribe: (input?: {
        types?: Array<("location.shutdown" | "models-dev.refreshed" | "credential.updated" | "credential.switched" | "integration.updated" | "provider.updated" | "model.updated" | "agent.updated" | "session.created" | "session.agent.selected" | "session.model.selected" | "session.moved" | "session.renamed" | "session.metadata.updated" | "session.permissions" | "session.viewed" | "session.archived" | "session.unarchived" | "session.usage.updated" | "session.deleted" | "session.forked" | "session.inbox.delivered" | "session.inbox.enqueued" | "session.inbox.cancelled" | "session.inbox.delivery.changed" | "session.execution.started" | "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" | "session.instructions.updated" | "session.synthetic" | "session.skill.activated" | "session.shell.started" | "session.shell.ended" | "session.step.started" | "session.step.first-token" | "session.step.streamed" | "session.step.ended" | "session.step.failed" | "session.text.started" | "session.text.delta" | "session.text.ended" | "session.reasoning.started" | "session.reasoning.delta" | "session.reasoning.ended" | "session.tool.input.started" | "session.tool.input.delta" | "session.tool.input.ended" | "session.tool.called" | "session.tool.durable" | "session.tool.progress" | "session.tool.success" | "session.tool.failed" | "session.retry.scheduled" | "session.compaction.started" | "session.compaction.delta" | "session.compaction.ended" | "session.compaction.failed" | "session.revert.staged" | "session.revert.cleared" | "session.revert.committed" | "filesystem.changed" | "reference.updated" | "permission.asked" | "permission.replied" | "plugin.updated" | "project.updated" | "worktree.updated" | "worktree.resolved" | "command.updated" | "config.updated" | "skill.updated" | "pty.created" | "pty.updated" | "pty.exited" | "pty.deleted" | "persistent-pty.added" | "persistent-pty.removed" | "persistent-pty.updated" | "shell.created" | "shell.exited" | "shell.deleted" | "experimental.job.updated" | "form.created" | "form.replied" | "form.cancelled" | "websearch.updated" | "experimental.push.updated" | "artifact.updated" | "session.asset.added" | "session.asset.updated" | "session.asset.removed" | "session.status" | "session.idle" | "tui.prompt.append" | "tui.command.execute" | "tui.toast.show" | "tui.session.select" | "installation.updated" | "installation.update-available" | "vcs.branch.updated" | "mcp.status.changed" | "mcp.resources.changed" | "experimental.mcp.event") | string>
      }) => Promise<void>
    }
    experimental: {
      artifacts: {
        create: (input: {
          location?: { directory?: string }
          title: string
          files: Record<string, string>
          entry?: string
          provider?: string
          visibility?: ArtifactVisibility
          sessionID?: SessionID
        }) => Promise<{
          location: LocationPublicRef
          data: ArtifactInfo
        }>
        delete: (input: {
          artifactID: string
          location?: { directory?: string }
        }) => Promise<void>
        get: (input: {
          artifactID: string
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: ArtifactContent
        }>
        list: (input?: {
          location?: { directory?: string }
          sessionID?: string
          provider?: string
        }) => Promise<{
          location: LocationPublicRef
          data: ArtifactInfo[]
        }>
        providers: (input?: {
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: ArtifactProvider[]
        }>
        update: (input: {
          artifactID: string
          location?: { directory?: string }
          title?: string
          files: Record<string, string>
          entry?: string
          sessionID?: SessionID
        }) => Promise<{
          location: LocationPublicRef
          data: ArtifactInfo
        }>
        view: (input: {
          artifactID: string
          location?: { directory?: string }
          path: string
        }) => Promise<string>
      }
      automation: {
        create: (input: {
          sessionID?: SessionID
          directory?: string
          name: string
          trigger: ExperimentalAutomationTrigger
          action: ExperimentalAutomationActionInput
          expires?: string
          timeout?: string
          state?: unknown
        }) => Promise<ExperimentalAutomationInfo>
        delete: (input: {
          automationID: string
        }) => Promise<void>
        get: (input: {
          automationID: string
        }) => Promise<ExperimentalAutomationInfo>
        list: (input?: {
          sessionID?: string
          directory?: string
        }) => Promise<ExperimentalAutomationInfo[]>
        pause: (input: {
          automationID: string
        }) => Promise<ExperimentalAutomationInfo>
        resume: (input: {
          automationID: string
        }) => Promise<ExperimentalAutomationInfo>
        run: (input: {
          automationID: string
        }) => Promise<ExperimentalAutomationInfo>
        update: (input: {
          automationID: string
          name?: string
          trigger?: ExperimentalAutomationTrigger
          action?: ExperimentalAutomationActionInput
          expires?: string | false
          timeout?: string | false
          state?: unknown
        }) => Promise<ExperimentalAutomationInfo>
      }
      blob: {
        content: (input: {
          blobID: string
        }) => Promise<string>
        create: (input: {
          name?: string
          sessionID?: string
          payload: string
        }) => Promise<BlobInfo>
        get: (input: {
          blobID: string
        }) => Promise<BlobInfo>
        list: (input?: {
          sessionID?: string
          mime?: string
          limit?: number
          cursor?: string
        }) => Promise<BlobListResponse>
        remove: (input: {
          blobID: string
        }) => Promise<void>
        update: (input: {
          blobID: string
          name?: string | null
          metadata?: BlobMetadata | null
        }) => Promise<BlobInfo>
      }
      browser: {
        tunnel: {
          grant: (input: {
            connectionID: unknown
            target: BrowserTunnelTarget
            ports?: number[] | null
          }) => Promise<void>
          token: (input: {
            "x-opencode-ticket"?: string
            connectionID: unknown
            protocol: 1
          }) => Promise<BrowserTunnelToken>
        }
      }
      config: {
        update: (input?: {
          shell?: string | null
          agents?: Record<string, {
            model?: ConfigModelShort | null
          }>
          experimental?: {
            mcp_apps?: boolean | null
            remote_gui_plugins?: boolean | null
          }
        }) => Promise<void>
      }
      device: {
        add: (input: {
          name: string
        }) => Promise<DeviceAddResult>
        file: {
          list: (input: {
            path: string
          }) => Promise<DeviceFileEntry[]>
          read: (input: {
            path: string
            ticket?: string
          }) => Promise<string>
          ticket: (input: {
            path: string
          }) => Promise<DeviceFileTicket>
        }
        list: (input?: {}) => Promise<DeviceInfo[]>
        remove: (input: {
          id: string
        }) => Promise<void>
        self: {
          worker: {
            register: (input: {
              key: string
              name?: string
              platform?: string
            }) => Promise<DeviceSelfWorkerResult>
            remove: (input?: {}) => Promise<void>
          }
        }
        update: (input: {
          id: string
          version?: string
          mode?: MachineUpdateMode
        }) => Promise<DeviceUpdateResult>
      }
      file: {
        unwatch: (input: {
          location?: { directory?: string }
          path: string
        }) => Promise<void>
        watch: (input: {
          location?: { directory?: string }
          path: string
        }) => Promise<void>
        write: (input: {
          location?: { directory?: string }
          path: string
          payload: string
        }) => Promise<{
          location: LocationPublicRef
          data: FileSystemWrite
        }>
      }
      flag: {
        get: (input?: {
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: Record<string, boolean>
        }>
      }
      generate: {
        decisions: (input: {
          model: ModelRef
          input: GenerateDecisionPart[]
          questions: GenerateDecisionQuestion[]
        }) => Promise<GenerateDecisionResult>
        image: (input: {
          model: ModelRef
          prompt: string
          images?: GenerateFile[]
          n?: number
          aspect?: GenerateImageAspect
          resolution?: GenerateImageResolution
        }) => Promise<GenerateImageResult>
        speech: (input: {
          model: ModelRef
          text: string
          voice?: string
          format?: string
          speed?: number
          language?: string
          instructions?: string
        }) => Promise<string>
        text: (input: {
          prompt: string
          model?: ModelRef | null
        }) => Promise<{
          text: string
        }>
        transcription: (input: {
          model: ModelRef
          audio: GenerateFile
          images?: GenerateImageFile[]
          language?: string
          prompt?: string
          timestamps?: "segment" | "word"
        }) => Promise<GenerateTranscriptionResult>
        video: {
          create: (input: {
            model: ModelRef
            prompt: string
            start?: GenerateImageFile
            end?: GenerateImageFile
            references?: GenerateFile[]
            duration?: number
            aspect?: GenerateVideoAspect
            resolution?: GenerateVideoResolution
            sound?: boolean
          }) => Promise<GenerateVideoRunning>
          get: (input: {
            id: string
          }) => Promise<GenerateVideoJob>
        }
      }
      integration: {
        wellknown: {
          add: (input: {
            location?: { directory?: string }
            url: string
          }) => Promise<void>
        }
      }
      job: {
        cancel: (input: {
          id: string
          quiet?: boolean
        }) => Promise<void>
        list: (input?: {
          sessionID?: string
          kind?: "shell" | "subagent" | "image" | "video" | "codemode"
          status?: "running" | "completed" | "error" | "cancelled"
          descendants?: boolean
        }) => Promise<JobInfo[]>
      }
      mcp: {
        add: (input: {
          server: string
          location?: { directory?: string }
          config: McpLocalConfigEncoded | McpRemoteConfigEncoded
        }) => Promise<void>
        app: {
          call: (input: {
            server: string
            location?: { directory?: string }
            sessionID: SessionID
            name: unknown
            arguments?: Record<string, unknown> | null
          }) => Promise<{
            location: LocationPublicRef
            data: McpAppCallResult
          }>
          resource: (input: {
            server: string
            location?: { directory?: string }
            sessionID: SessionID
            uri: string
          }) => Promise<{
            location: LocationPublicRef
            data: McpResourceContent
          }>
        }
        client: {
          token: (input: {
            location?: { directory?: string }
            name: string
            "x-opencode-ticket"?: string
          }) => Promise<{
            location: LocationPublicRef
            data: PtyTicketConnectToken
          }>
        }
        connect: (input: {
          server: string
          location?: { directory?: string }
        }) => Promise<void>
        disconnect: (input: {
          server: string
          location?: { directory?: string }
        }) => Promise<void>
        remove: (input: {
          server: string
          location?: { directory?: string }
        }) => Promise<void>
      }
      media: {
        get: (input: {
          hash: string
        }) => Promise<string>
      }
      migration: {
        v1: {
          status: (input?: {}) => Promise<{
            status: "required" | "completed"
          } | {
            status: "running"
            progress: {
              label: string
              numerator?: number | null
              denominator?: number | null
            }
          } | {
            status: "error"
            error: string
          }>
        }
      }
      pair: {
        cancel: (input: {
          id: string
        }) => Promise<void>
        status: (input: {
          id: string
        }) => Promise<DevicePairStatus>
      }
      persistentPty: {
        connectToken: (input: {
          ptyID: string
          "x-opencode-ticket"?: string
        }) => Promise<PtyTicketConnectToken>
        create: (input: {
          sessionID: string
          command?: string
          args: string[]
          cwd?: string
          title: string
          env: Record<string, string>
          size?: {
            cols: number
            rows: number
          }
        }) => Promise<PersistentPtyInfo>
        get: (input: {
          ptyID: string
        }) => Promise<PersistentPtyInfo>
        handoff: (input?: {}) => Promise<{
          handoff: PersistentPtyHandoff | null
        }>
        list: (input: {
          sessionID: string
        }) => Promise<PersistentPtyInfo[]>
        read: (input: {
          sessionID: string
          lines?: number
        }) => Promise<PersistentPtyReadResult | null>
        remove: (input: {
          ptyID: string
        }) => Promise<void>
        shutdown: (input?: {}) => Promise<void>
        snapshot: (input: {
          ptyID: string
        }) => Promise<PersistentPtySnapshot>
        update: (input: {
          ptyID: string
          attachmentID?: string
          size?: {
            cols: number
            rows: number
          }
          title?: string | null
        }) => Promise<PersistentPtyInfo>
      }
      plugin: {
        gui: {
          bundle: (input: {
            pluginID: string
            location?: { directory?: string }
          }) => Promise<string>
        }
      }
      push: {
        device: {
          register: (input: {
            deviceID: string
            callbackURL: string
            expiresAt: number
            publicKey: string
            platform: PushPlatform
            name: string
            settings?: PushDeviceSettings
          }) => Promise<PushRegistered>
          remove: (input: {
            deviceID: string
          }) => Promise<void>
          session: {
            remove: (input: {
              deviceID: string
              sessionID: string
            }) => Promise<void>
            set: (input: {
              deviceID: string
              sessionID: string
              level: PushLevel
              until?: number
            }) => Promise<PushBell>
          }
          update: (input: {
            deviceID: string
            paused?: boolean
            settings?: PushDeviceSettings
          }) => Promise<PushDevice>
        }
        get: (input?: {}) => Promise<PushInfo>
        session: {
          remove: (input: {
            sessionID: string
          }) => Promise<void>
          set: (input: {
            sessionID: string
            level: PushLevel
            until?: number
          }) => Promise<PushBell>
        }
        settings: {
          set: (input: {
            paused: boolean
            until?: number
          }) => Promise<PushSettings>
        }
      }
      session: {
        asset: (input: {
          sessionID: string
          type?: Array<"image" | "video" | "audio" | "document">
          order?: "asc" | "desc"
          counts?: boolean
          source?: "user" | "tool" | "generated" | "reply" | "written"
          messageID?: string
          distinct?: boolean
          limit?: number
          cursor?: string
        }) => Promise<SessionAssetListResponse>
        contextRaw: (input: {
          sessionID: string
          includePrompt?: boolean
        }) => Promise<SessionContextUsageRawInfo>
        contextUsage: (input: {
          sessionID: string
          topItems?: number
          includeText?: boolean
        }) => Promise<SessionContextUsageInfo>
        export: (input: {
          sessionID: string
          sanitize?: boolean
        }) => Promise<SessionTransferData>
        import: (input: {
          info: SessionInfo
          messages: unknown[]
          location?: LocationPublicRef | null
        }) => Promise<SessionInfo>
        instructions: {
          entry: {
            list: (input: {
              sessionID: string
            }) => Promise<InstructionEntryInfo[]>
            put: (input: {
              sessionID: string
              key: string
              value: unknown
            }) => Promise<void>
            remove: (input: {
              sessionID: string
              key: string
            }) => Promise<void>
          }
        }
        log: (input: {
          sessionID: string
          after?: number
          follow?: boolean
        }) => Promise<void>
        side: {
          create: (input: {
            sessionID: string
            question: string
          }) => Promise<SessionInfo>
          list: (input: {
            sessionID: string
          }) => Promise<SessionInfo[]>
          metadata: (input: {
            sessionID: string
          }) => Promise<{
            mainSessionID: SessionID
            agent?: AgentID | null
            model?: ModelRef | null
          } | null>
        }
        skill: (input: {
          sessionID: string
          id: SkillID
          resume?: boolean | null
        }) => Promise<void>
        stats: (input?: {
          from?: number
          to?: number
          project?: string
          timezone?: string
          tools?: "none" | "summary" | "detail"
        }) => Promise<SessionStatsInfo>
        wait: (input: {
          sessionID: string
        }) => Promise<void>
      }
      skill: {
        file: (input: {
          skillID: string
          location?: { directory?: string }
          path: string
        }) => Promise<string>
      }
      space: {
        reset: (input?: {}) => Promise<void>
        subscribe: (input: {
          stream: string
          spaces: Array<{
            space: SpaceName
            cursor: SpaceCursor1
          }>
        }) => Promise<void>
        sync: (input: {
          spaces: Array<{
            space: SpaceName
            cursor?: SpaceCursor1
          }>
        }) => Promise<{
          pages: SpacePage[]
        }>
        unsubscribe: (input: {
          stream: string
          spaces: SpaceName[]
        }) => Promise<void>
        write: (input: {
          changes: SpaceChange[]
        }) => Promise<{
          spaces: Array<{
            space: SpaceName
            revision: SpaceRevision
            cursor: SpaceCursor
          }>
        }>
      }
      usage: {
        limits: (input?: {
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: UsageLimitsInfo | null
        }>
      }
      voice: {
        models: (input?: {}) => Promise<{
          models: VoiceModel[]
          default?: string | null
        }>
        session: (input: {
          model: string
          session?: Record<string, unknown> | null
          transport: VoiceTransportInput
        }) => Promise<{
          transport: VoiceTransport
        }>
      }
    }
    file: {
      find: (input: {
        location?: { directory?: string }
        query: string
        type?: "file" | "directory"
        limit?: number
      }) => Promise<{
        location: LocationPublicRef
        data: FileSystemEntry[]
      }>
      list: (input?: {
        location?: { directory?: string }
        path?: string
      }) => Promise<{
        location: LocationPublicRef
        data: FileSystemEntry[]
      }>
      read: (input: {
        location?: { directory?: string }
        path: string
      }) => Promise<string>
    }
    form: {
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: FormInfo[]
      }>
    }
    integration: {
      command: {
        cancel: (input: {
          integrationID: string
          attemptID: string
          location?: { directory?: string }
        }) => Promise<void>
        connect: (input: {
          integrationID: string
          location?: { directory?: string }
          methodID: IntegrationMethodID
          label?: string | null
        }) => Promise<{
          location: LocationPublicRef
          data: IntegrationCommandAttempt
        }>
        status: (input: {
          integrationID: string
          attemptID: string
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: IntegrationCommandAttemptStatus
        }>
      }
      connect: {
        external: (input: {
          integrationID: string
          location?: { directory?: string }
          methodID: IntegrationMethodID
          answer?: FormAnswer | null
          label?: string | null
        }) => Promise<void>
        key: (input: {
          integrationID: string
          location?: { directory?: string }
          key: string
          answer?: FormAnswer | null
          label?: string | null
        }) => Promise<void>
      }
      get: (input: {
        integrationID: string
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: IntegrationInfo
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: IntegrationInfo[]
      }>
      oauth: {
        cancel: (input: {
          integrationID: string
          attemptID: string
          location?: { directory?: string }
        }) => Promise<void>
        complete: (input: {
          integrationID: string
          attemptID: string
          location?: { directory?: string }
          code?: string | null
        }) => Promise<void>
        connect: (input: {
          integrationID: string
          location?: { directory?: string }
          methodID: IntegrationMethodID
          answer?: FormAnswer | null
          label?: string | null
        }) => Promise<{
          location: LocationPublicRef
          data: IntegrationAttemptEncoded
        }>
        status: (input: {
          integrationID: string
          attemptID: string
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: IntegrationAttemptStatus
        }>
      }
    }
    location: {
      get: (input?: {
        location?: { directory?: string }
      }) => Promise<LocationPublicInfo>
      reload: (input?: {}) => Promise<void>
    }
    mcp: {
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: McpServer[]
      }>
      resource: {
        catalog: (input?: {
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: McpResourceCatalog
        }>
      }
    }
    message: {
      list: (input: {
        sessionID: string
        limit?: number
        order?: "asc" | "desc"
        cursor?: string
        type?: "agent-switched" | "model-switched" | "location-switched" | "user" | "synthetic" | "system" | "skill" | "shell" | "assistant" | "compaction" | "idle"
      }) => Promise<SessionMessagesResponse>
    }
    model: {
      default: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ModelInfo | null
      }>
      list: (input?: {
        location?: { directory?: string }
        types?: Array<("chat" | "decision" | "image" | "video" | "realtime" | "embedding" | "transcription" | "speech") | string>
      }) => Promise<{
        location: LocationPublicRef
        data: ModelInfo[]
      }>
    }
    permission: {
      create: (input: {
        sessionID: string
        id?: PermissionID | null
        action: string
        resources: string[]
        save?: string[]
        metadata?: Record<string, unknown>
        source?: PermissionSource
        agent?: AgentID | null
      }) => Promise<{
        id: PermissionID
        effect: PermissionEffect
      }>
      get: (input: {
        sessionID: string
        requestID: string
      }) => Promise<PermissionRequest>
      list: (input: {
        sessionID: string
      }) => Promise<PermissionRequest[]>
      reply: (input: {
        sessionID: string
        requestID: string
        decision: PermissionReply
        message?: string | null
      }) => Promise<void>
      request: {
        list: (input?: {
          location?: { directory?: string }
        }) => Promise<{
          location: LocationPublicRef
          data: PermissionRequest[]
        }>
      }
      saved: {
        list: (input?: {
          projectID?: string
        }) => Promise<PermissionSavedInfo[]>
        remove: (input: {
          id: string
        }) => Promise<void>
        update: (input: {
          id: string
          action?: string | null
          resource?: string | null
        }) => Promise<PermissionSavedInfo>
      }
    }
    plugin: {
      check: (input?: {
        location?: { directory?: string }
        target?: string | null
      }) => Promise<{
        location: LocationPublicRef
        data: PluginInfo[]
      }>
      gui: (input: {
        location?: { directory?: string }
        id: string
      }) => Promise<{
        location: LocationPublicRef
        data: PluginGuiBundle
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: PluginInfo[]
      }>
      update: (input: {
        location?: { directory?: string }
        targets: string[]
      }) => Promise<void>
    }
    project: {
      list: (input?: {
        archived?: boolean
      }) => Promise<Project[]>
      update: (input: {
        projectID: string
        canonical?: AbsolutePath
        name?: string
        icon?: ProjectIcon
        commands?: ProjectCommands
      }) => Promise<Project>
    }
    provider: {
      get: (input: {
        providerID: string
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ProviderInfo
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ProviderInfo[]
      }>
    }
    pty: {
      connect: {
        token: (input: {
          ptyID: string
          location?: { directory?: string }
          "x-opencode-ticket"?: string
        }) => Promise<{
          location: LocationPublicRef
          data: PtyTicketConnectToken
        }>
      }
      create: (input?: {
        location?: { directory?: string }
        command?: string
        args?: string[]
        cwd?: string
        title?: string
        env?: Record<string, string>
      }) => Promise<{
        location: LocationPublicRef
        data: Pty
      }>
      get: (input: {
        ptyID: string
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: Pty
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: Pty[]
      }>
      remove: (input: {
        ptyID: string
        location?: { directory?: string }
      }) => Promise<void>
      update: (input: {
        ptyID: string
        location?: { directory?: string }
        title?: string
        size?: {
          rows: number
          cols: number
        }
      }) => Promise<{
        location: LocationPublicRef
        data: Pty
      }>
    }
    reference: {
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ReferenceInfo[]
      }>
    }
    rpc: {
      call: (input: {
        rpcID: string
        method: string
        location?: { directory?: string }
        input?: unknown
      }) => Promise<RpcOutput>
    }
    server: {
      connect: (input: {
        code: string
        name?: string
      }) => Promise<PairingSession>
      info: (input?: {}) => Promise<ServerInfo>
      pair: (input?: {}) => Promise<PairingCode>
    }
    session: {
      active: (input?: {}) => Promise<Record<string, unknown>>
      background: (input: {
        sessionID: string
      }) => Promise<void>
      command: (input: {
        sessionID: string
        name: string
        text: string
        files?: PromptInputFileAttachment[]
        agents?: PromptAgentAttachment[]
        skills?: PromptInputSkillAttachment[]
        delivery?: SessionInboxDelivery | null
      }) => Promise<void>
      compact: (input: {
        sessionID: string
        id?: SessionMessageID | null
        delivery?: SessionInboxDelivery | null
      }) => Promise<SessionInboxCompaction>
      context: (input: {
        sessionID: string
      }) => Promise<SessionMessageInfo[]>
      create: (input?: {
        id?: SessionID | null
        parentID?: SessionID | null
        title?: string | null
        agent?: AgentID | null
        model?: ModelRef | null
        location?: LocationPublicRef | null
        metadata?: SessionMetadata | null
        permissions?: PermissionRuleset | null
      }) => Promise<SessionInfo>
      diff: (input: {
        sessionID: string
        from?: string
        to?: string
        context?: number
      }) => Promise<FileDiffInfo[]>
      environment: (input: {
        sessionID: string
        variables: Record<string, string>
      }) => Promise<void>
      fork: (input: {
        sessionID: string
        before?: SessionMessageID | null
      }) => Promise<SessionInfo>
      form: {
        cancel: (input: {
          sessionID: string
          formID: string
          message?: string
        }) => Promise<void>
        create: (input: {
          sessionID: string
          id?: FormID | null
          title: string
          metadata?: FormMetadata
          fields: FormFields
        }) => Promise<FormInfo>
        get: (input: {
          sessionID: string
          formID: string
        }) => Promise<FormDetail>
        list: (input: {
          sessionID: string
        }) => Promise<FormInfo[]>
        reply: (input: {
          sessionID: string
          formID: string
          answer: FormAnswer
        }) => Promise<void>
      }
      generate: (input: {
        sessionID: string
        prompt: string
        files?: PromptInputFileAttachment[]
        skills?: PromptInputSkillAttachment[]
      }) => Promise<{
        text: string
        tokens: TokenUsageInfo
        cost: MoneyUSD
      }>
      get: (input: {
        sessionID: string
      }) => Promise<SessionInfo>
      inbox: {
        cancel: (input: {
          sessionID: string
          inboxID: string
        }) => Promise<void>
        list: (input: {
          sessionID: string
        }) => Promise<SessionInboxInfo[]>
        update: (input: {
          sessionID: string
          inboxID: string
          delivery: SessionInboxDelivery
        }) => Promise<void>
      }
      interrupt: (input: {
        sessionID: string
        resume?: boolean
      }) => Promise<SessionInterruptResponse>
      list: (input?: {
        limit?: number
        order?: "asc" | "desc"
        search?: string
        parentID?: string
        archived?: boolean
        directory?: string
        project?: string
        subpath?: string
        cursor?: string
      }) => Promise<SessionsResponse>
      message: {
        get: (input: {
          sessionID: string
          messageID: string
        }) => Promise<SessionMessageInfo>
      }
      move: (input: {
        sessionID: string
        directory: AbsolutePath
        delivery?: SessionInboxDelivery | null
      }) => Promise<void>
      prompt: (input: {
        sessionID: string
        id?: SessionMessageID | null
        text: string
        files?: PromptInputFileAttachment[]
        agents?: PromptAgentAttachment[]
        skills?: PromptInputSkillAttachment[]
        metadata?: Record<string, unknown>
        delivery?: SessionInboxDelivery | null
        resume?: boolean | null
      }) => Promise<SessionInboxUser>
      remove: (input: {
        sessionID: string
      }) => Promise<void>
      revert: {
        clear: (input: {
          sessionID: string
        }) => Promise<void>
        commit: (input: {
          sessionID: string
        }) => Promise<void>
        stage: (input: {
          sessionID: string
          messageID: SessionMessageID
          files?: boolean | null
        }) => Promise<SessionRevert>
      }
      shell: (input: {
        sessionID: string
        id?: SessionMessageID | null
        command: string
      }) => Promise<void>
      switchAgent: (input: {
        sessionID: string
        agent: AgentID
      }) => Promise<void>
      switchModel: (input: {
        sessionID: string
        model: ModelRef
      }) => Promise<void>
      synthetic: (input: {
        sessionID: string
        id?: SessionMessageID | null
        text: string
        description?: string | null
        metadata?: Record<string, unknown>
        delivery?: SessionInboxDelivery | null
        resume?: boolean | null
      }) => Promise<SessionInboxSynthetic>
      update: (input: {
        sessionID: string
        title?: string | null
        metadata?: SessionMetadata | null
        permissions?: PermissionRuleset | null
        archived?: boolean | null
      }) => Promise<void>
      view: (input: {
        sessionID: string
        idle: number
      }) => Promise<void>
    }
    shell: {
      create: (input: {
        location?: { directory?: string }
        command: string
        cwd?: string
        timeout?: number
        metadata?: Record<string, unknown>
      }) => Promise<{
        location: LocationPublicRef
        data: ShellInfo
      }>
      get: (input: {
        id: string
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ShellInfo
      }>
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: ShellInfo[]
      }>
      output: (input: {
        id: string
        location?: { directory?: string }
        cursor?: number
        limit?: number
      }) => Promise<{
        location: LocationPublicRef
        data: {
          output: string
          cursor: number
          size: number
          truncated: boolean
        }
      }>
      remove: (input: {
        id: string
        location?: { directory?: string }
      }) => Promise<void>
    }
    skill: {
      list: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: SkillInfo[]
      }>
    }
    vcs: {
      base: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: VcsBase | null
      }>
      branch: {
        list: (input?: {
          location?: { directory?: string }
          search?: string
          limit?: number
        }) => Promise<{
          location: LocationPublicRef
          data: VcsBranchList
        }>
      }
      diff: (input: {
        location?: { directory?: string }
        mode: "working" | "branch" | "committed"
        base?: string
        context?: number
        untracked?: "files" | "folders"
      }) => Promise<{
        location: LocationPublicRef
        data: FileDiffInfo[]
      }>
      get: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: VcsInfo
      }>
      init: (input?: {
        location?: { directory?: string }
        provider?: string
      }) => Promise<void>
      status: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: VcsFileStatus[]
      }>
    }
    websearch: {
      providers: (input?: {
        location?: { directory?: string }
      }) => Promise<{
        location: LocationPublicRef
        data: WebSearchProvider[]
      }>
      query: (input: {
        location?: { directory?: string }
        query: string
        providerID?: WebSearchID
      }) => Promise<{
        location: LocationPublicRef
        data: WebSearchResponseEncoded
      }>
    }
    worktree: {
      create: (input: {
        projectID: ProjectID
        from?: AbsolutePath
        branch?: string
        directory?: AbsolutePath
        name?: string
      }) => Promise<WorktreeInfo>
      list: (input: {
        projectID: string
      }) => Promise<WorktreeList>
      refresh: (input: {
        projectID: ProjectID
      }) => Promise<void>
      remove: (input: {
        projectID: ProjectID
        directory: AbsolutePath
        force: boolean
      }) => Promise<void>
    }
  }

  export const contract: string
  export const client: Client
  export const IMAGE_BOUNDS: string
  export const FOCUS_INPUT: string
  export const FENCE_NODE: string
  export const KEEP: Render
  export const HIDE: Render

  export function define(setup: (setup: Setup) => void): PluginDefinition
  export function span(text: string, style?: SpanStyle): Span
  export function text(content: string | Span[], props?: TextProps): Node
  export function column(children: Node[], props?: BoxProps): Node
  export function row(children: Node[], props?: BoxProps): Node
  /**
   * A slot or route render of `node`; the host draws it with the node kinds a render takes (box, text, slot,
   * markdown and spinner).
   */
  export function show(node: Node): Render
  export function command(name: string, input?: string): Action
  export function click(name: string, input?: string): Click
  /** Starts `f(...)` as a task of its own, from a handler, a task or setup; it runs until it ends or waits. */
  export function spawn<Args extends unknown[]>(f: (...args: Args) => void | Promise<void>, ...args: Args): void
  /**
   * Runs each function as a task and waits until all settle: resolves to their values in order, or rejects with the
   * first error.
   */
  export function all<T extends readonly (() => unknown)[]>(
    fns: readonly [...T],
  ): Promise<{ -readonly [K in keyof T]: Awaited<ReturnType<T[K]>> }>
  /**
   * Waits `ms` milliseconds on the host's clock, at least 20 and a part of one kept (`Infinity` waits for ever).
   * Rejects when the host takes no timer (32 of the plugin wait) or cancels it (`AbortError`).
   */
  export function sleep(ms: number): Promise<void>
  /**
   * Runs `f(host)` every `ms` milliseconds in a task of its own, until `f` returns `false` or a sleep
   * fails. Started from a mount's handler, it is that mount's and ends when the mount closes.
   */
  export function every(ms: number, f: (host: Host) => boolean | void | Promise<boolean | void>): void
}
