import { expect, test } from "bun:test"
import { DialogMcp } from "../../src/component/dialog-mcp"
import { renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"
import { until } from "../fixture/turn"

const credential = (id: string) => ({ type: "credential" as const, id, label: id, active: true })

function fixture(removed: string[], added: { value: boolean }) {
  const integration = () => ({
    id: "mcp_test",
    name: "Test MCP",
    metadata: { source: "mcp" },
    methods: [{ id: "mcp_test", type: "oauth" as const, label: "Test MCP" }],
    connections: [
      ...(["cred_old"].filter((id) => !removed.includes(id)).map(credential)),
      ...(added.value ? [credential("cred_new")] : []),
    ],
  })
  const server = () => ({
    name: "test",
    integrationID: "mcp_test",
    status: removed.includes("cred_old") && !added.value ? { status: "needs_auth", error: "Sign in required" } : { status: "connected" },
  })
  return { integration, server }
}

test("MCP sign out requires confirmation and removes stored credentials", async () => {
  const removed: string[] = []
  const added = { value: false }
  const state = fixture(removed, added)
  await using setup = await renderLocal({
    fetch: (url, request) => {
      if (url.pathname === "/api/mcp") return json({ location: { directory }, data: [state.server()] })
      if (url.pathname === "/api/integration") return json({ location: { directory }, data: [state.integration()] })
      if (url.pathname.startsWith("/api/credential/") && request.method === "DELETE") {
        removed.push(url.pathname.slice("/api/credential/".length))
        return new Response(null, { status: 204 })
      }
    },
  })
  setup.dialog.replace(() => <DialogMcp initialServer="test" />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("sign out")

  setup.mockInput.pressKey("d", { ctrl: true })
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("again to sign out of test")
  expect(removed).toEqual([])

  setup.mockInput.pressKey("d", { ctrl: true })
  await until(async () => {
    await setup.renderOnce()
    return removed.length === 1
  })
  expect(removed).toEqual(["cred_old"])
})

test("MCP re-authentication replaces old credentials only after OAuth succeeds", async () => {
  const removed: string[] = []
  const added = { value: false }
  const completed = { value: false }
  let polls = 0
  const state = fixture(removed, added)
  await using setup = await renderLocal({
    fetch: (url, request) => {
      if (url.pathname === "/api/mcp") return json({ location: { directory }, data: [state.server()] })
      if (url.pathname === "/api/integration") return json({ location: { directory }, data: [state.integration()] })
      if (url.pathname === "/api/integration/mcp_test/connect/oauth" && request.method === "POST") {
        return json({
          data: {
            attemptID: "attempt_test",
            url: "https://example.com/authorize",
            instructions: "Authorize Test MCP",
            mode: "redirect",
            paste: false,
            time: { created: 0, expires: 60_000 },
          },
        })
      }
      if (url.pathname === "/api/integration/mcp_test/connect/oauth/attempt_test" && request.method === "GET") {
        polls += 1
        if (!completed.value) return json({ data: { status: "pending" } })
        added.value = true
        return json({ data: { status: "complete" } })
      }
      if (url.pathname.startsWith("/api/credential/") && request.method === "DELETE") {
        removed.push(url.pathname.slice("/api/credential/".length))
        return new Response(null, { status: 204 })
      }
    },
  })
  setup.dialog.replace(() => <DialogMcp initialServer="test" />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("sign in ctrl+r")

  setup.mockInput.pressKey("r", { ctrl: true })
  await until(async () => {
    await setup.renderOnce()
    return polls > 0
  })
  expect(removed).toEqual([])
  expect(added.value).toBe(false)

  completed.value = true
  await until(async () => {
    await setup.renderOnce()
    return removed.length === 1
  })
  expect(added.value).toBe(true)
  expect(removed).toEqual(["cred_old"])
  expect(removed).not.toContain("cred_new")
})

test("failed OAuth MCP offers signing in again from its error view", async () => {
  const removed: string[] = []
  const state = fixture(removed, { value: false })
  await using setup = await renderLocal({
    fetch: (url) => {
      if (url.pathname === "/api/mcp")
        return json({ location: { directory }, data: [{ ...state.server(), status: { status: "failed", error: "connect ECONNREFUSED" } }] })
      if (url.pathname === "/api/integration") return json({ location: { directory }, data: [state.integration()] })
    },
  })
  setup.dialog.replace(() => <DialogMcp initialServer="test" />)
  await setup.renderOnce()
  expect(setup.captureCharFrame()).not.toContain("ctrl+r")

  setup.mockInput.pressEnter()
  await until(async () => {
    await setup.renderOnce()
    return setup.captureCharFrame().includes("ECONNREFUSED")
  })
  expect(setup.captureCharFrame()).toContain("sign in s")
})
