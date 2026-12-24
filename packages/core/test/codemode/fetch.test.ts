import { describe, expect, spyOn, test } from "bun:test"
import { CodeMode, Extension, Host } from "@opencode/codemode"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { Permission } from "@opencode/core/permission"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID } from "@opencode/schema/tool"
import { Effect } from "effect"
import { permissionService } from "../lib/permission"
import { noToolCalls } from "../lib/tool"

const idempotent = (init?: Readonly<Record<string, unknown>>) => {
  const fetch = CodeModeFetch.extension.globals.fetch
  if (!(fetch instanceof Host.Fn) || typeof fetch.idempotent !== "function")
    throw new Error("fetch is not an async host function with a per-call idempotency predicate")
  return fetch.idempotent(init === undefined ? ["https://example.com/"] : ["https://example.com/", init])
}

const allowAll = permissionService({ assert: () => Effect.void, assertNotDenied: () => Effect.void })
const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeFetch.extension] })

const makeExecution = (signal = new AbortController().signal): CodeModeExecution.Service["Service"] => ({
  sessionID: Session.ID.make("ses_fetch"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_fetch"),
  id: CallID.make("call_fetch"),
  progress: () => Effect.void,
  tool: noToolCalls,
  signal,
})

const run = async (
  code: string,
  options: {
    readonly signal?: AbortSignal
    readonly permission?: Permission.Interface
    readonly api?: CodeModeApi.Interface
    readonly arrived?: Promise<void>
  } = {},
) => {
  const arrived = options.arrived
  const active = arrived
    ? CodeMode.make({
        tools: {},
        extensions: [
          CodeModeFetch.extension,
          Extension.make({
            name: "arrived",
            globals: { arrived: Host.fn(() => Effect.promise(() => arrived), { type: "async" }) },
          }),
        ],
      })
    : runtime
  const base = active.execute(code)
  const withApi = options.api ? Effect.provideService(base, CodeModeApi.Service, options.api) : base
  const result = await Effect.runPromise(
    withApi.pipe(
      Effect.provideService(CodeModeExecution.Service, makeExecution(options.signal)),
      Effect.provideService(Permission.Service, options.permission ?? allowAll),
    ),
  )
  if (!result.ok) throw new Error(`expected success, got ${result.error.kind}: ${result.error.message}`)
  return result.value
}

const caught = (body: string) => `
  try {
    ${body}
    return { ok: true }
  } catch (error) {
    return {
      ok: false,
      isDom: error instanceof DOMException,
      isTypeError: error instanceof TypeError,
      name: error.name,
      message: error.message,
    }
  }
`

const withServer = async (
  fetch: (request: Request) => Response | Promise<Response>,
  fn: (url: URL) => Promise<void>,
) => {
  const server = Bun.serve({ port: 0, fetch: (request) => fetch(request) })
  try {
    await fn(server.url)
  } finally {
    server.stop(true)
  }
}

const untilAbort = (signal: AbortSignal, finish: () => void) => {
  if (signal.aborted) {
    finish()
    return
  }
  signal.addEventListener("abort", finish, { once: true })
}

const hold = (request: Request, onArrive?: () => void) =>
  new Promise<Response>((resolve) => {
    onArrive?.()
    untilAbort(request.signal, () => resolve(new Response(null, { status: 499 })))
  })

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

describe("fetch signal", () => {
  test("aborts a slow request with AbortSignal.timeout as DOMException TimeoutError", () =>
    withServer(hold, async (url) => {
      const outcome = await run(caught(`await fetch(${JSON.stringify(url.href)}, { signal: AbortSignal.timeout(50) })`))
      expect(outcome).toMatchObject({ ok: false, isDom: true, name: "TimeoutError" })
    }))

  test("cancels an in-flight request with AbortController and rejects a pre-aborted signal", async () => {
    const arrived = Promise.withResolvers<void>()
    let hits = 0
    await withServer(
      (request) => {
        hits += 1
        return hold(request, () => arrived.resolve())
      },
      async (url) => {
        const href = JSON.stringify(url.href)
        const aborted = await run(
          `const c = new AbortController(); const p = fetch(${href}, { signal: c.signal }); await arrived(); c.abort(); ${caught("await p")}`,
          { arrived: arrived.promise },
        )
        expect(aborted).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
        expect(hits).toBe(1)

        const immediate = await run(caught(`await fetch(${href}, { signal: AbortSignal.abort() })`))
        expect(immediate).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
        expect(hits).toBe(1)
      },
    )
  })

  test("skips the 30 s default timeout when signal is given, keeping it for omitted or null", () =>
    withServer(
      () => new Response("ok"),
      async (url) => {
        const href = JSON.stringify(url.href)
        const spy = spyOn(AbortSignal, "timeout")
        const usedDefault = () => spy.mock.calls.some((args) => args[0] === 30_000)
        try {
          for (const [init, expected] of [
            ["", true],
            [", { signal: null }", true],
            [", { signal: new AbortController().signal }", false],
            [", { signal: AbortSignal.timeout(60_000) }", false],
          ] as const) {
            spy.mockClear()
            expect(await run(`return await (await fetch(${href}${init})).text()`)).toBe("ok")
            expect(usedDefault()).toBe(expected)
          }
        } finally {
          spy.mockRestore()
        }
      },
    ))

  test("still aborts on execution.signal when a caller passes signal", async () => {
    const arrived = Promise.withResolvers<void>()
    const execution = new AbortController()
    await withServer(
      (request) => hold(request, () => arrived.resolve()),
      async (url) => {
        const pending = run(
          caught(`await fetch(${JSON.stringify(url.href)}, { signal: new AbortController().signal })`),
          { signal: execution.signal },
        )
        await arrived.promise
        execution.abort()
        expect(await pending).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
      },
    )
  })

  test("preserves signal across redirect hops", async () => {
    const arrived = Promise.withResolvers<void>()
    await withServer(
      (request) =>
        new URL(request.url).pathname === "/start"
          ? Response.redirect(new URL("/slow", request.url).href, 302)
          : hold(request, () => arrived.resolve()),
      async (url) => {
        const href = JSON.stringify(new URL("/start", url).href)
        const outcome = await run(
          `const c = new AbortController(); const p = fetch(${href}, { signal: c.signal }); await arrived(); c.abort(); ${caught("await p")}`,
          { arrived: arrived.promise },
        )
        expect(outcome).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
      },
    )
  })

  test("rejects invalid signals with TypeError before asking permission", async () => {
    let asked = 0
    const permission = permissionService({ assert: () => Effect.sync(() => void (asked += 1)) })
    for (const url of ["https://example.com/", "opencode:///api/info"]) {
      for (const value of ["123", "{}", '"abort"', "true"]) {
        const outcome = await run(caught(`await fetch(${JSON.stringify(url)}, { signal: ${value} })`), { permission })
        expect(outcome).toMatchObject({
          ok: false,
          isTypeError: true,
          message: "fetch signal must be an AbortSignal.",
        })
      }
    }
    expect(asked).toBe(0)
  })

  test("forwards caller and execution signals to opencode://", async () => {
    const api = (onArrive: () => void): CodeModeApi.Interface => ({
      fetch: (request) =>
        Effect.tryPromise({
          try: () =>
            new Promise<Response>((_, reject) => {
              onArrive()
              untilAbort(request.signal, () => reject(request.signal.reason))
            }),
          catch: (error) => error as Error,
        }),
    })

    const callerArrived = Promise.withResolvers<void>()
    expect(
      await run(
        `const c = new AbortController(); const p = fetch("opencode:///api/info", { signal: c.signal }); await arrived(); c.abort(); ${caught("await p")}`,
        { api: api(() => callerArrived.resolve()), arrived: callerArrived.promise },
      ),
    ).toMatchObject({ ok: false, isDom: true, name: "AbortError" })

    const execArrived = Promise.withResolvers<void>()
    const execution = new AbortController()
    const pending = run(caught(`await fetch("opencode:///api/info", { signal: new AbortController().signal })`), {
      signal: execution.signal,
      api: api(() => execArrived.resolve()),
    })
    await execArrived.promise
    execution.abort()
    expect(await pending).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
  })
})

describe("fetch opencode:// URLs", () => {
  test("rejects backslashes in the path, traversal outside /api/, and extra leading slashes before asking permission", async () => {
    const asked: string[] = []
    const sent: string[] = []
    const permission = permissionService({
      assert: (request) => Effect.sync(() => void asked.push(...request.resources)),
    })
    const api: CodeModeApi.Interface = {
      fetch: (request) => {
        sent.push(request.url)
        return Effect.succeed(new Response("ok"))
      },
    }
    const invalid = [
      "opencode:///api/session\\..\\permission/request",
      "opencode:///api/session\\..\\..\\auth/connect/x",
      "opencode:///api/session\\..\\..\\openapi.json",
      "opencode:///\\evil.com/api/info",
      "opencode:///api/%2e%2e/openapi.json",
      "opencode:///api/session/../../openapi.json",
      "opencode:////api/info",
      "opencode:////evil.com/api/info",
      "opencode:////opencode.local/api/info",
      "opencode:////user:pass@opencode.local/api/info",
      "opencode:x@evil.com/api/info",
    ]
    for (const url of invalid) {
      const outcome = await run(caught(`await fetch(${JSON.stringify(url)})`), { permission, api })
      expect(outcome).toMatchObject({ ok: false, isTypeError: true })
    }
    expect(asked).toEqual([])
    expect(sent).toEqual([])
  })

  test("checks permission on the exact normalized path sent and allows backslashes in the query string", async () => {
    const asked: string[] = []
    const sent: string[] = []
    const permission = permissionService({
      assert: (request) => Effect.sync(() => void asked.push(...request.resources)),
    })
    const api: CodeModeApi.Interface = {
      fetch: (request) => {
        sent.push(request.url)
        return Effect.succeed(new Response("ok"))
      },
    }
    const cases = [
      ["opencode:///api/session/../permission/request", "/api/permission/request"],
      ["opencode:///api/..%2fopenapi.json", "/api/..%2fopenapi.json"],
      [
        "opencode:///api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
        "/api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
      ],
    ] as const
    for (const [url] of cases) {
      expect(await run(`return await (await fetch(${JSON.stringify(url)})).text()`, { permission, api })).toBe("ok")
    }
    expect(asked).toEqual(cases.map(([, expected]) => `opencode api get ${expected}`))
    expect(sent).toEqual(cases.map(([, expected]) => `http://opencode.local${expected}`))
  })

  test("rejects unsupported methods before asking permission", async () => {
    const asked: string[] = []
    const permission = permissionService({
      assert: (request) => Effect.sync(() => void asked.push(...request.resources)),
    })
    const api: CodeModeApi.Interface = { fetch: () => Effect.die("never sent") }
    for (const method of ["*", "?", "FOO", "POST ", "", 200, null]) {
      const outcome = await run(caught(`await fetch("opencode:///api/info", { method: ${JSON.stringify(method)} })`), {
        permission,
        api,
      })
      expect(outcome).toMatchObject({ ok: false, isTypeError: true })
    }
    expect(asked).toEqual([])
  })
})
