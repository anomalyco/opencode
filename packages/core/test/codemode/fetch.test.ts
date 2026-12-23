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

const allowAll = permissionService({
  assert: () => Effect.void,
  assertNotDenied: () => Effect.void,
})

const makeExecution = (signal = new AbortController().signal): CodeModeExecution.Service["Service"] => ({
  sessionID: Session.ID.make("ses_fetch"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_fetch"),
  id: CallID.make("call_fetch"),
  progress: () => Effect.void,
  tool: noToolCalls,
  signal,
})

const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeFetch.extension] })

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

const pendingResponse = (request: Request, onArrive?: () => void) =>
  new Promise<Response>((resolve) => {
    onArrive?.()
    if (request.signal.aborted) {
      resolve(new Response(null, { status: 499 }))
      return
    }
    request.signal.addEventListener("abort", () => resolve(new Response(null, { status: 499 })), { once: true })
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
  test("aborts a slow request with AbortSignal.timeout as a DOMException TimeoutError", async () => {
    const server = Bun.serve({
      port: 0,
      fetch: (request) => pendingResponse(request),
    })
    try {
      const outcome = await run(`
        try {
          await fetch(${JSON.stringify(server.url.href)}, { signal: AbortSignal.timeout(50) })
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `)
      expect(outcome).toEqual({ ok: false, isDom: true, name: "TimeoutError" })
    } finally {
      server.stop(true)
    }
  })

  test("cancels an in-flight request with AbortController and rejects a pre-aborted signal", async () => {
    const arrived = Promise.withResolvers<void>()
    let hits = 0
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        hits += 1
        return pendingResponse(request, () => arrived.resolve())
      },
    })
    try {
      const aborted = await run(
        `
        const controller = new AbortController()
        const pending = fetch(${JSON.stringify(server.url.href)}, { signal: controller.signal })
        await arrived()
        controller.abort()
        try {
          await pending
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `,
        { arrived: arrived.promise },
      )
      expect(aborted).toEqual({ ok: false, isDom: true, name: "AbortError" })
      expect(hits).toBe(1)

      const immediate = await run(`
        try {
          await fetch(${JSON.stringify(server.url.href)}, { signal: AbortSignal.abort() })
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `)
      expect(immediate).toEqual({ ok: false, isDom: true, name: "AbortError" })
      expect(hits).toBe(1)
    } finally {
      server.stop(true)
    }
  })

  test("skips the default 30 s timeout when a caller passes signal, and keeps it for omitted or null", async () => {
    const server = Bun.serve({
      port: 0,
      fetch: () => new Response("ok"),
    })
    const spy = spyOn(AbortSignal, "timeout")
    try {
      expect(await run(`return await (await fetch(${JSON.stringify(server.url.href)})).text()`)).toBe("ok")
      expect(spy.mock.calls).toEqual([[30_000]])

      spy.mockClear()
      expect(
        await run(`return await (await fetch(${JSON.stringify(server.url.href)}, { signal: null })).text()`),
      ).toBe("ok")
      expect(spy.mock.calls).toEqual([[30_000]])

      spy.mockClear()
      expect(
        await run(
          `return await (await fetch(${JSON.stringify(server.url.href)}, { signal: new AbortController().signal })).text()`,
        ),
      ).toBe("ok")
      expect(spy.mock.calls).toEqual([])

      spy.mockClear()
      expect(
        await run(
          `return await (await fetch(${JSON.stringify(server.url.href)}, { signal: AbortSignal.timeout(60_000) })).text()`,
        ),
      ).toBe("ok")
      expect(spy.mock.calls.some((args) => args[0] === 30_000)).toBe(false)
    } finally {
      spy.mockRestore()
      server.stop(true)
    }
  })

  test("still aborts on execution.signal when a caller passes signal", async () => {
    const arrived = Promise.withResolvers<void>()
    const execution = new AbortController()
    const server = Bun.serve({
      port: 0,
      fetch: (request) => pendingResponse(request, () => arrived.resolve()),
    })
    try {
      const pending = run(
        `
        try {
          await fetch(${JSON.stringify(server.url.href)}, { signal: new AbortController().signal })
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `,
        { signal: execution.signal },
      )
      await arrived.promise
      execution.abort()
      expect(await pending).toEqual({ ok: false, isDom: true, name: "AbortError" })
    } finally {
      server.stop(true)
    }
  })

  test("preserves signal across redirect hops", async () => {
    const arrived = Promise.withResolvers<void>()
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        if (new URL(request.url).pathname === "/start") return Response.redirect(new URL("/slow", request.url).href, 302)
        return pendingResponse(request, () => arrived.resolve())
      },
    })
    try {
      const outcome = await run(
        `
        const controller = new AbortController()
        const pending = fetch(${JSON.stringify(new URL("/start", server.url).href)}, { signal: controller.signal })
        await arrived()
        controller.abort()
        try {
          await pending
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `,
        { arrived: arrived.promise },
      )
      expect(outcome).toEqual({ ok: false, isDom: true, name: "AbortError" })
    } finally {
      server.stop(true)
    }
  })

  test("rejects invalid signals with TypeError before asking permission", async () => {
    let asked = 0
    const permission = permissionService({
      assert: () =>
        Effect.sync(() => {
          asked += 1
        }),
    })
    for (const url of ["https://example.com/", "opencode:///api/info"]) {
      for (const value of ["123", "{}", '"abort"', "true"]) {
        const outcome = await run(
          `
          try {
            await fetch(${JSON.stringify(url)}, { signal: ${value} })
            return { ok: true }
          } catch (error) {
            return { ok: false, isTypeError: error instanceof TypeError, message: error.message }
          }
        `,
          { permission },
        )
        expect(outcome).toEqual({
          ok: false,
          isTypeError: true,
          message: "fetch signal must be an AbortSignal.",
        })
      }
    }
    expect(asked).toBe(0)
  })

  test("forwards caller and execution signals to opencode:// without adding a default timeout", async () => {
    const spy = spyOn(AbortSignal, "timeout")
    try {
      const observed: Array<AbortSignal> = []
      const immediateApi: CodeModeApi.Interface = {
        fetch: (request) =>
          Effect.sync(() => {
            observed.push(request.signal)
            return new Response("ok")
          }),
      }
      expect(await run(`return await (await fetch("opencode:///api/info")).text()`, { api: immediateApi })).toBe("ok")
      expect(
        await run(`return await (await fetch("opencode:///api/info", { signal: new AbortController().signal })).text()`, {
          api: immediateApi,
        }),
      ).toBe("ok")
      expect(spy.mock.calls).toEqual([])
      expect(observed).toHaveLength(2)

      const abortableApi = (onArrive: () => void): CodeModeApi.Interface => ({
        fetch: (request) =>
          Effect.tryPromise({
            try: () =>
              new Promise<Response>((_, reject) => {
                onArrive()
                if (request.signal.aborted) {
                  reject(request.signal.reason)
                  return
                }
                request.signal.addEventListener("abort", () => reject(request.signal.reason), { once: true })
              }),
            catch: (error) => error as Error,
          }),
      })

      const callerArrived = Promise.withResolvers<void>()
      const callerOutcome = await run(
        `
        const controller = new AbortController()
        const pending = fetch("opencode:///api/info", { signal: controller.signal })
        await arrived()
        controller.abort()
        try {
          await pending
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `,
        {
          api: abortableApi(() => callerArrived.resolve()),
          arrived: callerArrived.promise,
        },
      )
      expect(callerOutcome).toEqual({ ok: false, isDom: true, name: "AbortError" })

      const execArrived = Promise.withResolvers<void>()
      const execution = new AbortController()
      const execPending = run(
        `
        try {
          await fetch("opencode:///api/info", { signal: new AbortController().signal })
          return { ok: true }
        } catch (error) {
          return { ok: false, isDom: error instanceof DOMException, name: error.name }
        }
      `,
        {
          signal: execution.signal,
          api: abortableApi(() => execArrived.resolve()),
        },
      )
      await execArrived.promise
      execution.abort()
      expect(await execPending).toEqual({ ok: false, isDom: true, name: "AbortError" })
    } finally {
      spy.mockRestore()
    }
  })
})