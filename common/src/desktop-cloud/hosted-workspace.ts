import type {
  HostedBrowserDataRequest,
  HostedBrowserDataResponses,
} from './browser-data'

/** The hosted renderer receives selectors and capabilities, never native credentials. */
export const HOSTED_WORKSPACE_PROTOCOL_VERSION = 1 as const
export const HOSTED_WORKSPACE_API_ORIGIN =
  'https://staging-2-api.freebuffweb.site'
export const HOSTED_WORKSPACE_ORIGIN = 'https://staging-2-auth.freebuffweb.site'
/** Exact reviewed pairs: a staging session must never cross into another environment. */
export const HOSTED_WORKSPACE_ENVIRONMENTS = [
  { apiOrigin: HOSTED_WORKSPACE_API_ORIGIN, authOrigin: HOSTED_WORKSPACE_ORIGIN },
  { apiOrigin: 'https://staging-api.freebuff.com', authOrigin: 'https://staging-auth.freebuff.com' },
  { apiOrigin: 'https://www.codebuff.com', authOrigin: 'https://freebuff.com' },
] as const

/**
 * AWS slots serve the API on `N.staging.codebuff.com` and auth/web on
 * `N.staging.freebuff.com`; `slotOrigins()` in `infra/staging/instance.ts` derives both
 * from the slot number. One reviewed rule rather than one entry per slot, and it still
 * pairs a single number: a session cannot cross slots.
 */
const SLOT_API_ORIGIN = /^https:\/\/([1-9][0-9]?)\.staging\.codebuff\.com$/
const SLOT_AUTH_ORIGIN = /^https:\/\/([1-9][0-9]?)\.staging\.freebuff\.com$/

export function isStagingSlotOriginPair(apiOrigin: string, authOrigin: string): boolean {
  const api = SLOT_API_ORIGIN.exec(apiOrigin)
  const auth = SLOT_AUTH_ORIGIN.exec(authOrigin)
  return api !== null && auth !== null && api[1] === auth[1]
}

/** A slot's auth origin from its API origin (`N.staging.codebuff.com` => `N.staging.freebuff.com`). */
export function stagingSlotAuthOrigin(apiOrigin: string): string | null {
  const api = SLOT_API_ORIGIN.exec(apiOrigin)
  return api ? `https://${api[1]}.staging.freebuff.com` : null
}

/** The origins a hosted workspace may open on: a reviewed pair, or one slot's pair. */
export function isHostedWorkspaceOrigin(apiOrigin: string, authOrigin: string): boolean {
  return HOSTED_WORKSPACE_ENVIRONMENTS.some(environment => environment.apiOrigin === apiOrigin && environment.authOrigin === authOrigin)
    || isStagingSlotOriginPair(apiOrigin, authOrigin)
}


export type HostedRuntimeProgress = {
  /** Absent from Desktops that only reported downloads: read it as `to-local`. */
  direction?: 'to-local' | 'to-cloud'
  phase: 'preparing' | 'downloading' | 'landing' | 'uploading' | 'starting'
  /** Bytes moved so far, in either direction. */
  receivedBytes: number
  /** Null while unknown; an upload streams, so it never knows its total. */
  totalBytes: number | null
}

/**
 * What a `runtime` request asked for, as Desktop's `desktop.workspace_native` and the hosted
 * page's `desktop.workspace_ipc` rows name it: `runtime:project` (a new chat's choices),
 * `runtime:status` (a chat's), or `runtime:<location>` (a move).
 */
export function hostedRuntimeIpcOperation(input: unknown): string {
  const scope = input && typeof input === 'object' ? (input as { threadId?: unknown; location?: unknown }) : {}
  if (typeof scope.location === 'string' && ['local', 'worktree', 'cloud', 'remote'].includes(scope.location))
    return `runtime:${scope.location}`
  return scope.threadId ? 'runtime:status' : 'runtime:project'
}

export type HostedWorkspaceConnection = {
  /** A per-chat checkout does not change the project’s default runtime. */
  threadId?: string
  projectId: string
  projectName: string
  sessionId: string
  bindingId: string
  phase: 'connecting' | 'connected' | 'reconnecting' | 'stopped'
  executionEnabled: boolean
}

export type HostedWorkspaceStatus = {
  deviceId?: string
  /** Local installation receipt, not an account or browser preference. */
  projectSetupCompleted?: boolean
  accountId: string | null
  enabled: boolean
  connections: HostedWorkspaceConnection[]
  /** Previously enrolled projects remain local while their computer is disconnected. */
  localProjects?: Array<{
    projectId: string
    projectName: string
    reconnectStatus?: 'connecting' | 'retrying' | 'needs-approval'
    reconnectMessage?: string
    /** Why Desktop's last automatic connect of this folder failed, while it keeps retrying (newer Desktop only). */
    reconnectReason?: string
    /** When Desktop next retries this folder on its own (epoch ms), while `retrying` (newer Desktop only). */
    reconnectRetryAt?: number
  }>
}

export type HostedWindowState = {
  fullScreen: boolean
  maximized: boolean
  canGoBack: boolean
  canGoForward: boolean
}

export type HostedBrowserScope = {
  projectId: string
  threadId: string
  /** Legacy chats use native-issued selectors and never enter Cloud history. */
  source?: 'local-history'
}
export type HostedBrowserViewSettings = {
  zoom: number
  colorScheme: 'system' | 'light' | 'dark'
  viewport: { width: number; height: number } | null
}
export type HostedBrowserTab = {
  id: string
  url: string
  title: string
  loading: boolean
  canGoBack: boolean
  canGoForward: boolean
  error?: string
  profileId?: string
  incognito?: boolean
  zoom?: number
  colorScheme?: HostedBrowserViewSettings['colorScheme']
  viewport?: HostedBrowserViewSettings['viewport']
  recording?: boolean
  /** Agent requests to reveal its tab; monotonic within this native browser lifetime. */
  reveal?: number
}
export type HostedBrowserSnapshot = {
  tabs: HostedBrowserTab[]
  activeTabId: string | null
  profiles?: Array<{ id: string; name: string }>
  defaults?: HostedBrowserViewSettings & { profileId: string }
  history?: Array<{ url: string; title: string }>
}
export type HostedBrowserAction =
  | { action: 'open'; url?: string; profileId?: string; incognito?: boolean }
  | { action: 'close'; tabId: string }
  | { action: 'select'; tabId: string }
  | { action: 'navigate'; tabId: string; to: string }
  | ({
      action: 'configure'
      tabId: string
    } & Partial<HostedBrowserViewSettings>)
  | { action: 'save-defaults'; tabId: string }
  | { action: 'profile-add'; name: string }
  | { action: 'profile-delete'; profileId: string }
  | {
      action: 'native'
      tabId: string
      command:
        | 'stop'
        | 'hardReload'
        | 'devtools'
        | 'clearCookies'
        | 'clearCache'
        | 'popout'
        | 'recordingStart'
        | 'recordingStop'
        | 'recordingStatus'
    }

export type HostedBrowserLayout = HostedBrowserScope & {
  tabId: string
  /** CSS pixels in the hosted page; null detaches the view without stopping its agent. */
  bounds: { x: number; y: number; width: number; height: number } | null
  /** Scroll position within a fixed-size preview (window pixels). Only a Desktop with `onPan` (0.0.202 to 0.0.204) reads it; newer ones fit the page. */
  scroll?: { x: number; y: number }
  /** Keep a still image under a web menu while the native view is detached. */
  occluded?: boolean
  /**
   * Where the page meets the workspace frame (CSS pixels). A Desktop that reads it shows the
   * page over its whole slot (`page`) and draws the frame's corner, ring and ledge over its
   * edges, matted from three captures: `key` 0 with nothing under the page, then 1 and 2 with
   * black and white painted there. `grip` is the resize handle's overlap of the page's left
   * edge. Older ones use `bounds`.
   */
  edge?: {
    page: { x: number; y: number; width: number; height: number }
    frame: { x: number; y: number; width: number; height: number }
    radius: number
    grip: number
    accent?: string
    key?: 0 | 1 | 2
  }
}

export type HostedTerminalFrame =
  | { type: 'ready'; generation: string; resumeSupported?: true }
  | { type: 'data'; data: string }
  | { type: 'replay-end' }
  | { type: 'exit'; exitCode: number }
  | { type: 'error'; message: string }

/** Selectors only: the native broker supplies the account, directory and PTY scope. */
export type HostedTerminalRequest = HostedBrowserScope & {
  sessionId: string
} & (
    | { operation: 'attach'; cols?: number; rows?: number; resumeGeneration?: string }
    | { operation: 'read'; viewerId: string }
    | { operation: 'detach'; viewerId: string }
    | { operation: 'input'; viewerId: string; generation: string; data: string }
    | {
        operation: 'resize'
        viewerId: string
        generation: string
        cols: number
        rows: number
      }
    | { operation: 'close' }
  )
export type HostedTerminalResponse = {
  viewerId?: string
  frames?: HostedTerminalFrame[]
  closed?: boolean
}

/** What the agent is doing, as the desktop companion shows it. */
export type HostedCompanionState =
  | 'idle'
  | 'thinking'
  | 'working'
  | 'running'
  | 'waiting'
  | 'needs-you'
  | 'question'
  | 'done'
  | 'celebrate'
  | 'stuck'

export type HostedCompanionActionId = 'approve' | 'deny' | 'open'

/** The companion's speech bubble: one short line, and buttons only where they answer something. */
export type HostedCompanionBubble = {
  text: string
  kind: 'status' | 'needs-you' | 'question' | 'done' | 'error'
  actions?: { id: HostedCompanionActionId; label: string }[]
}

export type HostedCompanionReport = {
  state: HostedCompanionState
  bubble?: HostedCompanionBubble | null
  /** The chat this is about: a click on the companion opens it. */
  threadId?: string | null
  /** The open question card the bubble's buttons answer. */
  requestId?: string | null
  /** The run, so a repeated report of the same moment (done, stuck) is not shown twice. */
  runId?: string | null
  /**
   * The run was started by a message typed in the companion: it glows while the run works, and a
   * finished run's summary is the long one (up to ~160 chars, three lines); any other finished run's
   * is one line of up to 72. Sent only when true.
   */
  fromCompanion?: boolean
  /**
   * Something worth a party, sent at most once per page load with whatever report goes out next;
   * Desktop main de-dupes across sessions, rate-limits and turns it into `celebrate`. Absent from
   * older pages.
   */
  milestone?: HostedCompanionMilestone
  /**
   * Runs that just ended in other chats while this report shows something else (another run, a
   * card): Desktop main counts each once (by `state:runId`) as unread and in the recap, without
   * changing what the pet shows. At most HOSTED_COMPANION_ENDED_MAX. Absent from older pages.
   */
  ended?: HostedCompanionEnded[]
}

/** A run that ended, as `HostedCompanionReport.ended` carries it. */
export type HostedCompanionEnded = {
  threadId: string
  runId: string
  status: 'done' | 'stuck'
  /** The done summary or the stuck reason, as the moment's bubble would say it; null: none. */
  text: string | null
  /** Started from the companion: `text` is the long summary. Sent only when true. */
  fromCompanion?: boolean
}

export const HOSTED_COMPANION_ENDED_MAX = 4

/**
 * Streak day 7 or 30 (the account's daily streak), the first finished run started from the pet,
 * a run of 30 minutes or more ending green, and the 100th run this page saw finish.
 */
export type HostedCompanionMilestone = 'streak_7' | 'streak_30' | 'first_pet_run' | 'long_run_green' | 'run_100'

export type HostedCompanionSettings = {
  enabled: boolean
  character: 'buffy' | 'doc' | 'chef' | 'old-buff' | 'rocker'
  /** Off: the pet stays idle whatever the agent does. */
  reactions: boolean
  /** Bounce and badge the Dock icon while Freebuff waits on the user (macOS). */
  badge: boolean
  /** A party for milestones; off, a calm done instead. */
  celebrate: boolean
  /** Minutes away before the pet sleeps; 0 is never. */
  sleepAfterMin: 5 | 10 | 30 | 0
  /** A soft chime once per needs-you request. */
  sound: boolean
  /** The ⌥Space shortcut. */
  shortcut: boolean
}

/**
 * A companion button for the request it was shown with, or a message to Buffy. A typed reply to
 * a question carries its `requestId` and `threadId`. Older shells can also send summary context.
 */
export type HostedCompanionAction =
  | { id: HostedCompanionActionId; requestId: string | null; threadId: string | null }
  | { id: 'send'; text: string; requestId: string | null; threadId: string | null; reply?: boolean }

export type HostedWorkspaceMenuCommand = 'new-tab' | 'close-tab' | 'reopen-tab' | 'open-project' | 'settings' | 'zoom-in' | 'zoom-out' | 'zoom-reset'

export type HostedNativeAgent = {
  harness: import('./agents').NativeCliAgent
  installed: boolean
  signedIn?: boolean
  /** Connected to the account in Settings → Model Providers (agent-logins.ts). */
  connected?: boolean
  pending?: boolean
  needsUpdate?: boolean
  canInstall: boolean
  models: Array<{
    id: string
    label: string
    tagline: string
    efforts?: readonly ('minimal' | 'low' | 'medium' | 'high' | 'xhigh' | 'max' | 'ultra')[]
    serviceTiers?: readonly import('./agents').CodexServiceTier[]
  }>
}
export type HostedNativeAgentsRequest = {
  operation: 'status' | 'recheck' | 'install' | 'update'
  harness?: import('./agents').NativeCliAgent
}

/** A folder Claude Code, Codex, Cursor or Antigravity worked in on this computer, as the page may see it: names
 * and a window-scoped id, never a path. */
export type HostedRecentProjectFolder = {
  id: string
  name: string
  /** The containing folder's name, to tell two `web` folders apart. */
  parentName: string
  sources: Array<'claude-code' | 'codex' | 'cursor' | 'antigravity'>
  lastActiveAt: string | null
}

/** Folder paths stay in Electron; the hosted form receives only a scoped selection receipt. */
export type HostedLocalProjectInput = {
  id: string
  name: string
  folderId?: string
  templateId?: string
}

/** This computer's install id (as Cloud lists its devices) and its servers. */
export type LocalMcpHostList = {
  deviceId: string | null
  servers: import('./local-mcp').LocalMcpServerView[]
  /** Whether those servers reached the account's chats. Builds before 11-12 omit it. */
  cloud?: import('./local-mcp').LocalMcpCloudStatus
}

/** macOS's answer for Desktop's notifications (HostedWorkspaceHost.notificationPermission). */
export type DesktopNotificationPermission = 'allowed' | 'blocked' | 'not-asked' | 'unknown'

export type HostedWorkspaceHost = {
  /** Local branch names only; native resolves the enrolled folder and refuses unsafe switches. */
  projectBranches?(input: { projectId: string; branch?: string }): Promise<{
    current: string | null
    branches: string[]
    /** What a worktree with no starting branch fetches (`origin/main`); older builds omit it. */
    defaultBranch?: string
  } | null>
  setupAntigravity?(operation: 'install' | 'update'): Promise<{ agents: HostedNativeAgent[] }>
  antigravityLogin?: {
    start(): Promise<{ handle: string; url: string; expiresAt: number }>
    complete(handle: string, code: string): Promise<void>
    cancel(handle: string): Promise<void>
    logout?(): Promise<void>
  }
  nativeAgents?(input: HostedNativeAgentsRequest): Promise<{ agents: HostedNativeAgent[] }>
  /** Answers only a native-issued quit request; never grants a generic IPC capability. */
  quit?: {
    onRequest(listener: (id: number) => void): () => void
    answer(id: number, accepted: boolean): void
  }
  /** Native owns the full approval prompt; commands and directories never enter hosted IPC. */
  elevations?: {
    review(): Promise<void>
  }
  /**
   * Settings > General > Diagnose (freebuff-desktop/src/server/services/diagnose). Builds without
   * it omit the key, and the page hides Diagnose. Repairs take only a handle a scan minted.
   */
  diagnostics?: {
    run(options?: { deep?: boolean; includePaths?: boolean; includeChatTitles?: boolean }): Promise<import('../doctor/types').DoctorReport>
    repair(input: { kind: import('../doctor/types').DoctorRepairKind; ref?: string }): Promise<import('../doctor/types').DoctorRepairResult>
    undo(undoRef: string): Promise<import('../doctor/types').DoctorRepairResult>
  }
  /**
   * Integrations > Custom: MCP servers on this computer (local-mcp.ts). Builds without it omit the
   * key, and Integrations lists only the account's other computers' servers.
   */
  localMcp?: {
    list(): Promise<LocalMcpHostList>
    add(server: import('./local-mcp').LocalMcpAddInput): Promise<LocalMcpHostList>
    remove(id: string): Promise<LocalMcpHostList>
    setEnabled(id: string, enabled: boolean): Promise<LocalMcpHostList>
  }
  /**
   * Settings > Hooks: the user's hooks on this computer (`~/.agents/hooks.json`, hooks-host.ts).
   * Builds without it omit the key, and Settings hides Hooks. Every call answers with the whole list.
   * `setEnabled(id, true)` always re-approves the version on disk through Desktop's native
   * confirmation, even for a hook already enabled. A cancelled or declined confirmation resolves
   * with the list unchanged, never rejects; so does a cancelled `add`. Everything else that stops a
   * change rejects with a short readable message: busy (another approval open), unavailable (no
   * secure storage), the same bytes declined within the last minute, this window paused after three
   * declines in a minute, a command or matcher Desktop cannot show for approval, a matcher the
   * hooks file would not load (`matcherProblem`, refused before the confirmation), a file already
   * holding `HOOKS_LIMIT` hooks, a hook that changed since the list, and a file Desktop will not
   * rewrite. A rejected add says the shared rules' sentence (hooks.ts), as `hookAddInput` does.
   *
   * `rename`, `remove` and `setEnabled(id, true)` must pass `expected`, the row's own `{event, matcher,
   * command, timeout}` as the list gave them (`HookListedBytes`): Desktop acts only when this window
   * was listed exactly those bytes at that id and the file still holds them, else it rejects with
   * `HOOK_CHANGED_ON_DISK`. The `expected` argument to `remove` and `setEnabled` remains optional so
   * an older page still compiles. `setEnabled(id, false)` ignores it.
   * `rename` only changes the display label. Pass the row's current `displayName` in `expected`.
   * Passing null for the new label clears it.
   */
  hooks?: {
    list(): Promise<import('./hooks-host').HooksHostList>
    add(hook: import('./hooks-host').HookAddInput): Promise<import('./hooks-host').HooksHostList>
    rename?(id: string, displayName: string | null, expected: import('./hooks-host').HookRenameExpected): Promise<import('./hooks-host').HooksHostList>
    remove(id: string, expected?: import('./hooks-host').HookListedBytes): Promise<import('./hooks-host').HooksHostList>
    setEnabled(
      id: string,
      enabled: boolean,
      expected?: import('./hooks-host').HookListedBytes,
    ): Promise<import('./hooks-host').HooksHostList>
  }
  /** Desktop-only discovery. Paths, command bodies and connector credentials never return to the page. */
  setupImport?: {
    scan(): Promise<{ items: import('../setup-import/types').SetupImportItem[] }>
    apply(ids: string[]): Promise<{ results: import('../setup-import/types').SetupImportResult[] }>
  }
  /** Mirrors cloud-managed local work for the native quit confirmation. */
  activity?: {
    report(busy: boolean): Promise<void>
  }
  /**
   * The desktop companion (freebuff-desktop/electron/companion/README.md): the page reports what
   * the agent is doing, on transitions only, and receives the companion bubble's buttons. Absent
   * on shells without a companion; the page must treat it as optional.
   */
  companion?: {
    /**
     * This shell defaults companions off in Settings (electron/companion/settings.cjs). Older
     * shells defaulted them on and omit this flag, so production stays admin-only on them.
     */
    defaultOff?: boolean
    report(report: HostedCompanionReport): Promise<void>
    /**
     * Whether this account may have a companion. Desktop runs nothing of it until this says true.
     * Absent on older shells.
     */
    setAvailable?(available: boolean): Promise<void>
    /**
     * Which characters this account has unlocked. Until a page says so Desktop
     * locks nothing (an older page never does). Absent on older shells.
     */
    setUnlocks?(unlocks: import('../constants/freebuff-companions').CompanionUnlocksForDesktop): Promise<void>
    /** The active theme's three base colours: the companion is tinted from them as the app's Buffy is. */
    setColors?(colors: { surface: string; accent: string; text: string }): Promise<void>
    onAction(callback: (action: HostedCompanionAction) => void): () => void
    /** Acknowledge a typed message once the workspace has accepted it. Absent on older shells. */
    onSend?(callback: (action: Extract<HostedCompanionAction, { id: 'send' }>) => boolean | Promise<boolean>): () => void
    /**
     * The companion's mic: Desktop hands the page a recorded WAV to transcribe exactly as its
     * composer does (`/api/workspace/dictation`); the text goes back to the companion's compose
     * box. Absent on shells whose companion has no mic.
     */
    onTranscribe?(callback: (audio: ArrayBuffer) => Promise<string>): () => void
    /**
     * Usage the companion saw (a hover, a poke, dictation, visible time): small enums and buckets
     * only, re-checked by the page before it is captured (companion-usage.ts). Absent on older shells.
     */
    onUsage?(callback: (usage: unknown) => void): () => void
    /** Null on a shell that keeps no companion settings. */
    settings(): Promise<HostedCompanionSettings | null>
    setSettings(patch: Partial<HostedCompanionSettings>): Promise<HostedCompanionSettings | null>
  }
  /**
   * The native updater (freebuff-desktop/electron/updater.cjs). While this
   * window is the workspace, the local window that used to show update cards is
   * hidden, so the page renders them. Subscribing tells native the page does;
   * without a subscriber, native answers a menu check with its own dialogs.
   */
  updates?: {
    pending(): Promise<import('./desktop-update').UpdateCard | null>
    action(action: import('./desktop-update').UpdateAction): Promise<string>
    check(): Promise<import('./desktop-update').UpdateCheckResult>
    onCard(listener: (card: import('./desktop-update').UpdateCard | null) => void): () => void
  }
  /**
   * Settings > General > Discord: the "Playing Freebuff" Rich Presence switch
   * (freebuff-desktop/electron/discord-presence.cjs). `null` when the build has
   * no presence. Older builds omit the key, and the page hides the switch.
   */
  discordPresence?: {
    enabled(): Promise<boolean | null>
    setEnabled(enabled: boolean): Promise<boolean | null>
  }
  /**
   * Whether macOS shows this app's notifications
   * (freebuff-desktop/electron/notification-permission.cjs): `unknown` off macOS and wherever
   * Desktop cannot tell. `request()` asks macOS's one-time question only while it is `not-asked`.
   * Older builds omit the key, and the page shows no permission notices.
   */
  notificationPermission?: {
    state(): Promise<DesktopNotificationPermission>
    request(): Promise<DesktopNotificationPermission>
    openSettings(): Promise<boolean>
    onChange(listener: (state: DesktopNotificationPermission) => void): () => void
  }
  /** Open a reviewed HTTP(S) authorization link in the system browser. */
  openExternal?(url: string): Promise<void>
  /** Text editing is restricted to this window and native's allowlisted commands. */
  onTextContextMenu?: import('../types/text-menu').TextMenuBridge['onTextContextMenu']
  textEdit?: import('../types/text-menu').TextMenuBridge['textEdit']
  shortcuts?: {
    setBindings(bindings: Record<string, string | null>): Promise<void>
    setRecording(recording: boolean): Promise<void>
    onCommand(listener: (command: HostedWorkspaceMenuCommand) => void): () => void
  }
  /**
   * The window frame follows the account appearance this page paints: the preference, and on
   * dark/light the title bar's palette colours (#rrggbb). Older Desktop builds omit it.
   */
  setTheme?(
    theme: 'dark' | 'light' | 'system',
    titleBarColors?: { color: string; symbolColor: string },
  ): Promise<void>
  appearance?: {
    snapshot(): Promise<{
      accountId: string
      installationId: string
      preferences: unknown
    }>
    wallpaper(source: string): Promise<{ source: string }>
  }

  localConversations?: import('./local-conversations').LocalConversationsHost
  /** This native build understands source-qualified legacy browser/terminal scopes. */
  localHistoryPanels?: true
  /** This native build branches a forked chat's Claude Code or Codex session (`forkSession` on
   *  `harness_start`), so the sidebar offers Fork on its chats. Older builds omit it. */
  chatFork?: true
  /** This native build forks a chat in its own worktree into a worktree of the fork's own
   *  (`runtime` with `fork`, Desktop hosted-runtime.ts `worktreeFork`). Older builds omit it. */
  worktreeFork?: true
  /** This native build runs a side chat's turns read-only (`readOnly` on `harness_start`), so the
   *  chat menu offers Side chat on its chats. Older builds omit it. */
  sideChat?: true
  /** This native build resumes a rolled-back Claude Code chat at its kept turn (`resumeSessionAt`
   *  on `harness_start`), so Roll back and Edit are offered on its messages. Older builds omit it. */
  claudeRollback?: true
  /** This native build forks a rolled-back Codex chat's thread through its kept turn
   *  (`resumeSessionAt` on `harness_start`, `thread/fork` with `lastTurnId`), so Edit is offered on
   *  its messages. Older builds omit it. */
  codexRollback?: true
  /** This native build forks a Codex thread before a turn (`forkBeforeTurnId` on `harness_start`),
   *  so a Codex chat's side chat opens while its turn runs. Older builds omit it. */
  codexForkBeforeTurn?: true
  /** This native build branches an Antigravity session via ACP `session/fork` (`forkSession` on
   *  `harness_start`), so Fork and Side chat work on Antigravity chats. Older builds omit it. */
  antigravityFork?: true
  files?: import('./hosted-files').HostedFilesHost
  git?: import('./hosted-git').HostedGitHost
  /** A local Claude Code or Codex chat's background tasks and subagents (`hosted-tasks.ts`). Older
   *  builds omit it; builds before Codex's answer a Codex chat with no process. */
  tasks?: import('./hosted-tasks').HostedTasksHost
  /** Open a project's or chat's folder in an app on this computer. Older builds omit it. */
  openIn?: import('./hosted-open-in').HostedOpenInHost
  protocolVersion: typeof HOSTED_WORKSPACE_PROTOCOL_VERSION
  platform: string
  launchId?: string
  appVersion: string
  buildSha?: string
  /** This Desktop opens Antigravity to every account (the release after 0.0.210). Older shells omit it and stay staff-only. */
  antigravityEveryone?: boolean
  nativeProtocolVersion?: number
  customTitleBar?: boolean
  /**
   * The native window stays hidden until the authenticated workspace has rendered. For the first
   * window of a launch that waited on nobody, this resolves once that window is shown, with when
   * Desktop's process started (ms since the epoch): where App start is timed from (ui-latency.ts).
   * Otherwise, and on an older Desktop, it resolves at once with nothing.
   */
  ready?(): Promise<{ processStartedAt?: number } | void>
  /** Discover native run locations or explicitly change a chat’s sandbox. */
  runtime?(scope: {
    projectId: string
    threadId?: string
    location?: 'local' | 'worktree' | 'cloud'
    sourceBranch?: string
    /** A new worktree chat's first message: titled to name the chat and its branch. Sent only
     * when discovery answered `supportsWorktreeTitle`. */
    prompt?: string
    /**
     * Fork this chat, which runs in its own worktree, into a new worktree with a copy of its files
     * (`worktreeFork`). `chatId` is the fork's id, kept across retries. Answered in `forked`.
     */
    fork?: { chatId: string }
  }): Promise<{
    /** `remote`: the chat runs on another of the account's computers, which is awake. */
    location: 'local' | 'worktree' | 'cloud' | 'remote'
    choices: Array<'local' | 'worktree' | 'cloud' | 'remote'>
    /** After a move from another computer: the composer model to continue with, when the chat's
     * harness is not on this one. */
    model?: string
    /** Shown grayed out, with why: `no-checkout`, this computer has no clone of the project's
     * repository; `origin-unavailable`, the computer its folder is on does not answer; `origin-only`,
     * only that computer can start it (Cloud, which it uploads); `cloud-only`, a new chat in a Cloud
     * project with no folder on this computer (the page sets it: Local downloads an existing chat). */
    unavailable?: Array<{
      location: 'local' | 'worktree' | 'cloud' | 'remote'
      reason: 'no-checkout' | 'origin-unavailable' | 'origin-only' | 'cloud-only'
    }>
    /**
     * Multiplayer: this chat is one a teammate shared, on their computer, and this Desktop forks it
     * here: `location: 'local'` copies its files into a new local project of this account's and
     * answers the fork in `forked` (shared-fork.ts). Older Desktops omit it, and fork nothing.
     */
    sharedFork?: true
    /** The fork a `location: 'local'` request made of a teammate's shared chat, or a `fork` request
     * made of a worktree chat. */
    forked?: { chat: import('./history').CloudHistoryChat; projectId: string }
    supportsWorktreeSourceBranch?: boolean
    supportsWorktreeTitle?: boolean
    /**
     * A new chat's first turn may run read-only on this computer while the chat moves to Cloud
     * (warmup.ts): the move tolerates that turn. Older builds omit it and need the move first.
     */
    supportsOpener?: boolean
    worktreeSourceBranch?: string | null
    progress?: HostedRuntimeProgress
    /**
     * A move that started and did not finish (its request failed, or Desktop quit). Another choice
     * is refused until it finishes: a request for this location and branch finishes it. Builds
     * before 11-18 omit it.
     */
    pendingMove?: { location: 'local' | 'worktree' | 'cloud'; sourceBranch?: string }
    /** Display-only metadata resolved by native code for the authenticated chat. */
    workspace?: {
      projectName: string
      projectPath: string
      directory: string
      branch: string | null
      worktree: boolean
    }
  }>
  /** Sites for a chat running on this computer, read from its own checkout. Older builds omit it. */
  sitesContext?(scope: { projectId: string; threadId: string }): Promise<
    import('../sites/project-context').SiteCompatibility & {
      /** Desktop's `Site` rows (freebuff-desktop/src/shared/sites.ts). */
      sites: unknown[]
    }
  >
  /** The Publish button for a chat running on this computer: builds its checkout, streams stages. */
  sitesPublish?(
    input: {
      projectId: string
      threadId: string
      environment: 'preview' | 'production'
      siteId?: string
      name?: string
    },
    onEvent: (event: import('../sites/publish-events').SitePublishEvent) => void,
  ): Promise<import('../sites/publish-events').SitePublishResult>
  /** Persist a device-backed cloud chat before native panels or first-send placement. */
  prepareLocalChat?(scope: HostedBrowserScope): Promise<HostedBrowserScope>
  /** An archived device chat gives back its Desktop connection unless something still runs in it. */
  releaseLocalChat?(scope: HostedBrowserScope): Promise<void>
  terminal?: {
    request(input: HostedTerminalRequest): Promise<HostedTerminalResponse>
  }
  window?: {
    state(): Promise<HostedWindowState>
    action(
      action: 'minimize' | 'maximize' | 'close' | 'back' | 'forward',
    ): Promise<void>
    onState(listener: (state: HostedWindowState) => void): () => void
    /**
     * macOS only (newer Desktop): the window's own buttons, which the interface size does not
     * scale. The page places the centre of the first one, in window pixels; `span` is how far
     * the three reach from that centre.
     */
    buttons?: {
      span: number
      place(centre: { x: number; y: number }): Promise<void>
    }
  }
  browser?: {
    data?<T extends HostedBrowserDataRequest>(
      input: HostedBrowserScope & { tabId: string; request: T },
    ): Promise<HostedBrowserDataResponses[T['action']]>
    snapshot(scope: HostedBrowserScope): Promise<HostedBrowserSnapshot>
    action(
      request: HostedBrowserScope & { action: HostedBrowserAction },
    ): Promise<HostedBrowserSnapshot>
    layout(request: HostedBrowserLayout): Promise<void | { image: string }>
    /** Set by a Desktop that pans a fixed page larger than its slot (0.0.202 to 0.0.204). Newer Desktops fit the page and omit it. */
    onPan?(callback: (scope: HostedBrowserScope, tabId: string, delta: { x: number; y: number }) => void): () => void
    onChanged?(
      listener: (
        scope: HostedBrowserScope,
        snapshot: HostedBrowserSnapshot,
      ) => void,
    ): () => void
    onFocusAddress?(
      listener: (scope: HostedBrowserScope, tabId: string) => void,
    ): () => void
  }
  /** Save first-project completion on this Desktop installation only. */
  completeProjectSetup?(): Promise<void>
  /** A selected project may connect its known local folder; no other folder is enrolled. */
  status(projectId?: string, trigger?: 'startup' | 'project-selection' | 'automatic-retry' | 'manual-retry'): Promise<HostedWorkspaceStatus>
  localProjects?: {
    pickFolder(): Promise<{ id: string; name: string } | null>
    create(input: HostedLocalProjectInput): Promise<HostedWorkspaceConnection>
    /** Removing a project: this computer lets go of its folder for it, if it has one. `shared`:
     * the folder had joined another computer's project, which stays (older builds omit it). */
    forget?(input: { projectId: string }): Promise<{ shared: boolean } | null>
    /** Newest first, at most eight; older builds omit both. Opening one enrolls it like the picker. */
    recentFolders?(): Promise<HostedRecentProjectFolder[]>
    openRecentFolder?(id: string): Promise<HostedWorkspaceConnection | null>
  }
  openLocalProject(): Promise<HostedWorkspaceConnection | null>
  disconnect(sessionId: string): Promise<void>
  /** Clears native credentials and the hosted browser session together. */
  signOut?(): Promise<void>
  returnToDesktop(): Promise<void>
}

/** Capability detection is presentation only; native IPC checks its sender/account. */
export function hostedWorkspaceHost(
  value: unknown,
): HostedWorkspaceHost | null {
  if (!value || typeof value !== 'object') return null
  const host = value as Partial<HostedWorkspaceHost>
  return host.protocolVersion === HOSTED_WORKSPACE_PROTOCOL_VERSION &&
    typeof host.platform === 'string' &&
    typeof host.appVersion === 'string' &&
    ['status', 'openLocalProject', 'disconnect', 'returnToDesktop'].every(
      (name) => typeof host[name as keyof HostedWorkspaceHost] === 'function',
    )
    ? (host as HostedWorkspaceHost)
    : null
}
