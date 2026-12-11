import type { McpAppDocument } from "./mcp-app"

/** Loading an MCP App's view: its document comes from the server, and `attempts` keeps a late load from settling a retry. */
export type McpAppState =
  | { readonly status: "loading"; readonly attempt: number }
  | { readonly status: "ready"; readonly attempt: number; readonly document: McpAppDocument }
  | { readonly status: "failed"; readonly attempt: number; readonly message: string }

export type McpAppEvent =
  | { readonly type: "loaded"; readonly attempt: number; readonly document: McpAppDocument }
  | { readonly type: "failed"; readonly attempt: number; readonly message: string }
  | { readonly type: "retried" }

export type McpAppEffect = { readonly type: "load"; readonly attempt: number }

export type McpAppTransition = {
  readonly state: McpAppState
  readonly effects: readonly McpAppEffect[]
}

/** Starts loading as the view mounts. */
export function createMcpAppState(): McpAppTransition {
  return { state: { status: "loading", attempt: 1 }, effects: [{ type: "load", attempt: 1 }] }
}

export function transitionMcpApp(state: McpAppState, event: McpAppEvent): McpAppTransition {
  if (event.type === "retried") {
    if (state.status !== "failed") return { state, effects: [] }
    const attempt = state.attempt + 1

    return { state: { status: "loading", attempt }, effects: [{ type: "load", attempt }] }
  }

  if (state.status !== "loading" || event.attempt !== state.attempt) return { state, effects: [] }

  if (event.type === "loaded")
    return { state: { status: "ready", attempt: state.attempt, document: event.document }, effects: [] }

  return { state: { status: "failed", attempt: state.attempt, message: event.message }, effects: [] }
}

/** What the view's slot shows: a loading line, the failure with a retry, or the view itself. */
export function viewMcpApp(state: McpAppState) {
  return {
    loading: state.status === "loading",
    failure: state.status === "failed" ? state.message : undefined,
    document: state.status === "ready" ? state.document : undefined,
  }
}
