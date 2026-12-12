import type {
  ExperimentalMcpAppCallInput,
  FileDiffInfo,
  McpAppCallResult,
  McpResourceContent,
  SessionInfo,
  SessionStatus,
  ShellOutputInput,
  ShellOutputOutput,
} from "@opencode/client/promise"
import { createSimpleContext } from "@opencode/ui/context"
import { PreloadMultiFileDiffResult } from "@pierre/diffs/ssr"

export type SessionSummary = Pick<SessionInfo, "id" | "parentID" | "title" | "time" | "fork">

type ProviderCatalog = {
  all: Map<string, { models: Record<string, { name: string; speed?: { base: string; id: string } }> }>
  default: {
    [key: string]: string
  }
  connected: Array<string>
}

type Data = {
  agent?: {
    name: string
    color?: string
  }[]
  provider?: ProviderCatalog
  session: SessionSummary[]
  session_status: {
    [sessionID: string]: SessionStatus
  }
  session_diff: {
    [sessionID: string]: FileDiffInfo[]
  }
  session_diff_preload?: {
    [sessionID: string]: PreloadMultiFileDiffResult<unknown, undefined>[]
  }
}

/** Names a finished turn by its Session and the user message that opened it. */
export type TurnDiffInput = { sessionID: string; from: string }

/** A turn's diff load as the host reports it; a turn not loaded yet reads as `loading`. */
export type TurnDiffState =
  | { readonly status: "loading" }
  | { readonly status: "ready"; readonly diffs: readonly FileDiffInfo[] }
  | { readonly status: "failed" }

/** The host's cache of the files each finished turn changed. */
export type TurnDiffSource = {
  state: (input: TurnDiffInput) => TurnDiffState
  /** Starts loading the turn's diffs, or retries a failed load; does nothing while loading or once loaded. */
  load: (input: TurnDiffInput) => void
}

export type NavigateToSessionFn = (sessionID: string) => void

export type SessionHrefFn = (sessionID: string) => string

export type ReadMediaUrlFn = (uri: string, mime: string, signal?: AbortSignal) => Promise<string | undefined>

export type PeekMediaUrlFn = (uri: string, mime: string) => string | undefined

/** A file in the result of a call in a Session, by the call's ID and the file's position in the call's content. */
export type ToolFileInput = { sessionID: string; callID: string; index: number; mime: string }

/** Reads tool-result files the host keeps without their bytes, one at a time as they show. */
export type ToolFileSource = {
  read: (input: ToolFileInput, signal?: AbortSignal) => Promise<string | undefined>
  peek: (input: ToolFileInput) => string | undefined
}

/** Reads an MCP App's resources and calls its server's tools for the view a call shows. Views show only where it is given. */
export type McpAppSource = {
  read: (input: { sessionID: string; server: string; uri: string }, signal?: AbortSignal) => Promise<McpResourceContent>
  call: (input: {
    sessionID: string
    server: string
    name: string
    arguments: NonNullable<ExperimentalMcpAppCallInput["arguments"]>
  }) => Promise<McpAppCallResult>
  openLink: (url: string) => void
  /** The app's version, which views read in `hostInfo`. */
  version: string
}

export type SecretRequestPending = {
  readonly formID: string
  readonly sessionID: string
  readonly name: string
  readonly reason?: string
  readonly defaultScope: "global" | "project"
  readonly projectID?: string
  readonly location?: { readonly directory: string; readonly workspaceID?: string }
}

export type SecretRequestHost = {
  readonly pending: (input: { readonly callID?: string; readonly name?: string }) => SecretRequestPending | undefined
  readonly save: (input: {
    readonly formID: string
    readonly sessionID: string
    readonly name: string
    readonly value: string
    readonly scope: "global" | "project"
    readonly projectID?: string
    readonly location?: { readonly directory: string; readonly workspaceID?: string }
  }) => Promise<void>
  readonly dismiss: (input: {
    readonly formID: string
    readonly sessionID: string
    readonly location?: { readonly directory: string; readonly workspaceID?: string }
  }) => Promise<void>
}

export const {
  use: useData,
  provider: DataProvider,
  context: DataContext,
} = createSimpleContext({
  name: "Data",
  init: (props: {
    data: Data
    directory: string
    sessionID?: string
    /** Whether message meta names the agent; the app follows its Show agent setting. Defaults to true. */
    agents?: boolean
    shellRunning?: (id: string) => boolean
    shellOutput?: (input: ShellOutputInput) => Promise<ShellOutputOutput>
    turnDiff?: TurnDiffSource
    readMedia?: ReadMediaUrlFn
    peekMedia?: PeekMediaUrlFn
    toolFile?: ToolFileSource
    mcpApp?: McpAppSource
    secretRequest?: SecretRequestHost
    onNavigateToSession?: NavigateToSessionFn
    onSessionHref?: SessionHrefFn
    /** Resolved feature flags of the session's location, from the server's experimental flag endpoint. */
    flags?: Readonly<Record<string, boolean>>
  }) => {
    return {
      get store() {
        return props.data
      },
      get directory() {
        return props.directory
      },
      get sessionID() {
        return props.sessionID
      },
      get agents() {
        return props.agents ?? true
      },
      get flags() {
        return props.flags
      },
      /** Whether the server reports `key` on for the session's location; off when unknown. */
      flag(key: string) {
        return props.flags?.[key] === true
      },
      navigateToSession: props.onNavigateToSession,
      sessionHref: props.onSessionHref,
      shellRunning: props.shellRunning,
      shellOutput: props.shellOutput,
      get turnDiff() {
        return props.turnDiff
      },
      readMedia: props.readMedia,
      peekMedia: props.peekMedia,
      toolFile: props.toolFile,
      mcpApp: props.mcpApp,
      get secretRequest() {
        return props.secretRequest
      },
    }
  },
})
