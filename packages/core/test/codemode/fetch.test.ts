import { afterAll, beforeEach, describe, expect, test } from "bun:test"
import { Host } from "@opencode/codemode"
import { App } from "@opencode/core/app"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Permission } from "@opencode/core/permission"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID } from "@opencode/schema/tool"
import { Effect } from "effect"
import { permissionService } from "../lib/permission"

const idempotent = (init?: Readonly<Record<string, unknown>>) => {
  const fetch = CodeModeFetch.extension.globals.fetch
  if (!(fetch instanceof Host.Fn) || typeof fetch.idempotent !== "function")
    throw new Error("fetch is not an async host function with a per-call idempotency predicate")
  return fetch.idempotent(init === undefined ? ["https://example.com/"] : ["https://example.com/", init])
}

describe("fetch idempotency", () => {
  test("retries only a GET or HEAD", () => {
    expect(idempotent()).toBe(true)
    expect(idempotent({})).toBe(true)
    expect(idempotent({ method: "get" })).toBe(true)
    expect(idempotent({ method: "HEAD" })).toBe(true)
    expect(idempotent({ method: "post" })).toBe(false)
    expect(idempotent({ method: "DELETE" })).toBe(false)
  })

  test("does not retry a method that is not a string", () => {
    expect(idempotent({ method: 200 })).toBe(false)
    expect(idempotent({ method: null })).toBe(false)
    expect(idempotent({ method: {} })).toBe(false)
  })
})

// These run fetch for real, inside a Code Mode program, so the redirect option crosses guest to host and the response
// comes back as the program sees it.
const requests: Array<string> = []

const server = Bun.serve({
  port: 0,
  fetch(request) {
    const path = new URL(request.url).pathname
    requests.push(path)
    switch (path) {
      case "/301":
        return new Response("moved", { status: 301, headers: { location: "/ok" } })
      case "/302":
        return new Response("moved", { status: 302, headers: { location: "/ok" } })
      case "/303":
        return new Response("moved", { status: 303, headers: { location: "/ok" } })
      case "/307":
        return new Response(null, { status: 307, headers: { location: "/ok" } })
      case "/308":
        return new Response(null, { status: 308, headers: { location: "/ok" } })
      case "/301-without-location":
        return new Response("moved", { status: 301 })
      case "/ok":
        return new Response("ok")
      default:
        return new Response("missing", { status: 404 })
    }
  },
})

afterAll(() => server.stop(true))
beforeEach(() => (requests.length = 0))

const url = (path: string) => `${server.url.origin}${path}`
const base = JSON.stringify(server.url.origin)

const context = {
  sessionID: Session.ID.make("ses_codemode_fetch"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_codemode_fetch"),
  id: CallID.make("call_codemode_fetch"),
  progress: () => Effect.void,
  tool: { call: () => Effect.die("no tool calls in the fetch tests") },
}

/** A permission service that records the first ask and the later hop checks instead of asking anyone. */
const permission = () => {
  const asserted: Array<string> = []
  const hops: Array<string> = []
  const service = permissionService({
    assert: (input) => {
      asserted.push(...input.resources)
      return Effect.void
    },
    assertNotDenied: (input) => {
      hops.push(...input.resources)
      return Effect.void
    },
  })
  return { service, asserted, hops }
}

/** Runs a program and parses the JSON text Code Mode returns for its value. */
const execute = async (code: string, service: Permission.Interface) => {
  const created = CodeModeTool.create({
    inventory: { tools: new Map() },
    mode: CodeModeTool.plain,
    executeTool: () => Effect.die("no tool calls in the fetch tests"),
    permission: service,
  })
  const settled = await Effect.runPromise(
    created
      .execute({ code }, context)
      .pipe(
        Effect.provideService(CodeModeSnapshots.Service, CodeModeSnapshots.memory()),
        Effect.provideService(App.Service, App.make({ version: "test" })),
      ),
  )
  return JSON.parse(settled.output.output as string)
}

describe("fetch redirect", () => {
  test("manual hands back each redirect status without following it", async () => {
    const { service, asserted, hops } = permission()
    const results = await execute(
      `const base = ${base}
const results = []
for (const path of ["/301", "/302", "/303", "/307", "/308"]) {
  const response = await fetch(base + path, { redirect: "manual" })
  results.push({
    status: response.status,
    redirected: response.redirected,
    location: response.headers.get("location"),
    url: response.url,
    text: await response.text(),
  })
}
return JSON.stringify(results)`,
      service,
    )
    expect(results).toEqual([
      { status: 301, redirected: false, location: "/ok", url: url("/301"), text: "moved" },
      { status: 302, redirected: false, location: "/ok", url: url("/302"), text: "moved" },
      { status: 303, redirected: false, location: "/ok", url: url("/303"), text: "moved" },
      { status: 307, redirected: false, location: "/ok", url: url("/307"), text: "" },
      { status: 308, redirected: false, location: "/ok", url: url("/308"), text: "" },
    ])
    expect(requests).toEqual(["/301", "/302", "/303", "/307", "/308"])
    expect(asserted).toEqual(["/301", "/302", "/303", "/307", "/308"].map(url))
    expect(hops).toEqual([])
  })

  test("error fails on a redirect status, with or without a location, and returns an ordinary response", async () => {
    const { service, hops } = permission()
    const results = await execute(
      `const base = ${base}
const results = []
for (const path of ["/301", "/307", "/301-without-location"]) {
  try {
    const response = await fetch(base + path, { redirect: "error" })
    results.push("resolved " + response.status)
  } catch (error) {
    results.push(error.name + ": " + error.message)
  }
}
const ok = await fetch(base + "/ok", { redirect: "error" })
results.push(ok.status, ok.redirected, await ok.text())
return JSON.stringify(results)`,
      service,
    )
    expect(results).toEqual([
      'TypeError: fetch got a 301 redirect with redirect: "error".',
      'TypeError: fetch got a 307 redirect with redirect: "error".',
      'TypeError: fetch got a 301 redirect with redirect: "error".',
      200,
      false,
      "ok",
    ])
    expect(requests).toEqual(["/301", "/307", "/301-without-location", "/ok"])
    expect(hops).toEqual([])
  })

  test("an unknown redirect mode fails before the request and the permission ask", async () => {
    const { service, asserted } = permission()
    const results = await execute(
      `const base = ${base}
const results = []
for (const redirect of ["bogus", "FOLLOW", null, 1]) {
  try {
    await fetch(base + "/ok", { redirect })
    results.push("resolved")
  } catch (error) {
    results.push(error.name)
  }
}
return JSON.stringify(results)`,
      service,
    )
    expect(results).toEqual(["TypeError", "TypeError", "TypeError", "TypeError"])
    expect(requests).toEqual([])
    expect(asserted).toEqual([])
  })

  test("follow, the default, follows each hop through its permission check", async () => {
    const { service, asserted, hops } = permission()
    const results = await execute(
      `const base = ${base}
const results = []
for (const init of [undefined, { redirect: "follow" }]) {
  const response = await fetch(base + "/301", init)
  results.push({
    status: response.status,
    redirected: response.redirected,
    url: response.url,
    text: await response.text(),
  })
}
return JSON.stringify(results)`,
      service,
    )
    expect(results).toEqual([
      { status: 200, redirected: true, url: url("/ok"), text: "ok" },
      { status: 200, redirected: true, url: url("/ok"), text: "ok" },
    ])
    expect(requests).toEqual(["/301", "/ok", "/301", "/ok"])
    expect(asserted).toEqual([url("/301"), url("/301")])
    expect(hops).toEqual([url("/ok"), url("/ok")])
  })
})
