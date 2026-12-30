export type ServerProcess = {
  readonly id: string
  readonly pid?: number
}

type Output = {
  readonly output: string
  readonly cursor: number
  readonly url?: string
}

export type WebServerState =
  | { readonly status: "idle"; readonly attempt: number; readonly directory?: string }
  | { readonly status: "starting"; readonly attempt: number; readonly directory: string }
  | ({
      readonly status: "running"
      readonly attempt: number
      readonly directory: string
      readonly process: ServerProcess
      readonly error?: string
    } & Output)
  | ({
      readonly status: "stopping"
      readonly attempt: number
      readonly directory: string
      readonly process: ServerProcess
    } & Output)
  | { readonly status: "importing"; readonly attempt: number; readonly directory: string }
  | { readonly status: "creating-worktree"; readonly attempt: number; readonly directory: string }
  | ({
      readonly status: "failed"
      readonly attempt: number
      readonly directory?: string
      readonly message: string
    } & Partial<Output>)

export type WebServerEvent =
  | { readonly type: "directory.selected"; readonly directory: string }
  | { readonly type: "start.requested"; readonly directory: string }
  | { readonly type: "start.succeeded"; readonly attempt: number; readonly process: ServerProcess }
  | { readonly type: "start.failed"; readonly attempt: number; readonly message: string }
  | {
      readonly type: "server.found"
      readonly attempt: number
      readonly directory: string
      readonly process: ServerProcess
      readonly output: string
      readonly cursor: number
    }
  | {
      readonly type: "output.received"
      readonly attempt: number
      readonly id: string
      readonly output: string
      readonly cursor: number
      readonly running: boolean
    }
  | { readonly type: "output.failed"; readonly attempt: number; readonly id: string; readonly message: string }
  | { readonly type: "stop.requested" }
  | { readonly type: "stop.succeeded"; readonly attempt: number }
  | { readonly type: "stop.failed"; readonly attempt: number; readonly message: string }
  | { readonly type: "import.requested"; readonly directory: string }
  | { readonly type: "import.succeeded"; readonly attempt: number; readonly directory: string }
  | { readonly type: "import.failed"; readonly attempt: number; readonly message: string }
  | { readonly type: "worktree.requested"; readonly directory: string }
  | { readonly type: "worktree.succeeded"; readonly attempt: number; readonly directory: string }
  | { readonly type: "worktree.failed"; readonly attempt: number; readonly message: string }

export const INITIAL_WEB_SERVER_STATE: WebServerState = Object.freeze({ status: "idle", attempt: 0 })

export function transitionWebServer(state: WebServerState, event: WebServerEvent): WebServerState {
  if (event.type === "directory.selected") {
    if (state.directory === event.directory) return state
    return { status: "idle", attempt: state.attempt + 1, directory: event.directory }
  }

  if (event.type === "start.requested") {
    if (state.status !== "idle" && state.status !== "failed") return state
    return { status: "starting", attempt: state.attempt + 1, directory: event.directory }
  }

  if (event.type === "import.requested" || event.type === "worktree.requested") {
    if (state.status !== "idle" && state.status !== "failed") return state
    return {
      status: event.type === "import.requested" ? "importing" : "creating-worktree",
      attempt: state.attempt + 1,
      directory: event.directory,
    }
  }

  if (
    state.status === "starting" &&
    (event.type === "start.succeeded" || event.type === "start.failed") &&
    state.attempt === event.attempt
  ) {
    if (event.type === "start.succeeded")
      return {
        status: "running",
        attempt: state.attempt,
        directory: state.directory,
        process: event.process,
        output: "",
        cursor: 0,
      }
    if (event.type === "start.failed")
      return { status: "failed", attempt: state.attempt, directory: state.directory, message: event.message }
  }

  if (state.status === "idle" && event.type === "server.found") {
    if (state.attempt !== event.attempt || state.directory !== event.directory) return state
    return {
      status: "running",
      attempt: state.attempt,
      directory: state.directory,
      process: event.process,
      output: event.output,
      cursor: event.cursor,
      url: previewUrl(event.output),
    }
  }

  if (state.status === "running" && event.type === "output.received") {
    if (state.attempt !== event.attempt || state.process.id !== event.id) return state
    const output = tailOutput(state.output + event.output)
    if (!event.running)
      return {
        status: "failed",
        attempt: state.attempt,
        directory: state.directory,
        message: "The project server stopped.",
        output,
        cursor: event.cursor,
        url: previewUrl(output) ?? state.url,
      }
    return {
      ...state,
      output,
      cursor: event.cursor,
      url: previewUrl(output) ?? state.url,
      error: undefined,
    }
  }

  if (state.status === "running" && event.type === "output.failed") {
    if (state.attempt !== event.attempt || state.process.id !== event.id) return state
    return { ...state, error: event.message }
  }

  if (state.status === "running" && event.type === "stop.requested")
    return { ...state, status: "stopping", attempt: state.attempt + 1 }

  if (
    state.status === "stopping" &&
    (event.type === "stop.succeeded" || event.type === "stop.failed") &&
    state.attempt === event.attempt
  ) {
    if (event.type === "stop.succeeded") return { status: "idle", attempt: state.attempt, directory: state.directory }
    if (event.type === "stop.failed") return { ...state, status: "failed", message: event.message }
  }

  if (
    (state.status === "importing" || state.status === "creating-worktree") &&
    (event.type === "import.succeeded" ||
      event.type === "import.failed" ||
      event.type === "worktree.succeeded" ||
      event.type === "worktree.failed") &&
    state.attempt === event.attempt
  ) {
    if (event.type === "import.succeeded" || event.type === "worktree.succeeded")
      return { status: "idle", attempt: state.attempt, directory: event.directory }
    if (event.type === "import.failed" || event.type === "worktree.failed")
      return { status: "failed", attempt: state.attempt, directory: state.directory, message: event.message }
  }

  return state
}

export function previewUrl(output: string) {
  const matches = Array.from(
    output.matchAll(/https?:\/\/(?:localhost|127(?:\.\d{1,3}){3}|0\.0\.0\.0|\[::1\]):\d+(?:\/[^\s'"`]*)?/gi),
  )
  const found = matches.at(-1)?.[0]
  if (!found) return
  return found.replace(/[),.;]+$/, "")
}

function tailOutput(output: string) {
  return output.split(/\r?\n/).slice(-200).join("\n").slice(-1_000_000)
}
