import { describe, expect, test } from "bun:test"
import type { McpAppDocument } from "./mcp-app"
import { createMcpAppState, transitionMcpApp, viewMcpApp } from "./mcp-app-machine"

const document: McpAppDocument = {
  html: "<html></html>",
  allow: "",
  border: true,
  csp: { connectDomains: [], resourceDomains: [], frameDomains: [], baseUriDomains: [] },
  permissions: [],
}

describe("MCP App machine", () => {
  test("loads the view as it mounts and shows it once loaded", () => {
    const initial = createMcpAppState()

    expect(initial.effects).toEqual([{ type: "load", attempt: 1 }])
    expect(viewMcpApp(initial.state)).toEqual({ loading: true, failure: undefined, document: undefined })

    const ready = transitionMcpApp(initial.state, { type: "loaded", attempt: 1, document })

    expect(viewMcpApp(ready.state)).toEqual({ loading: false, failure: undefined, document })
  })

  test("retries a failed load, and a late result of the failed attempt settles nothing", () => {
    const failed = transitionMcpApp(createMcpAppState().state, { type: "failed", attempt: 1, message: "offline" })

    expect(viewMcpApp(failed.state).failure).toBe("offline")

    const retried = transitionMcpApp(failed.state, { type: "retried" })

    expect(retried.effects).toEqual([{ type: "load", attempt: 2 }])
    expect(transitionMcpApp(retried.state, { type: "loaded", attempt: 1, document }).state).toBe(retried.state)
    expect(viewMcpApp(transitionMcpApp(retried.state, { type: "loaded", attempt: 2, document }).state).document).toBe(
      document,
    )
  })

  test("ignores a retry while loading or shown", () => {
    const loading = createMcpAppState().state

    expect(transitionMcpApp(loading, { type: "retried" }).state).toBe(loading)

    const ready = transitionMcpApp(loading, { type: "loaded", attempt: 1, document }).state

    expect(transitionMcpApp(ready, { type: "retried" }).state).toBe(ready)
  })
})
