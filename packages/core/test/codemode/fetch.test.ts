import { describe, expect, spyOn, test } from "bun:test"
import { CodeMode, Extension, Host } from "@opencode/codemode"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { CodeModeBun } from "@opencode/core/codemode/bun"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeFetch } from "@opencode/core/codemode/fetch"
import { FileAccess } from "@opencode/core/file-access"
import { Location } from "@opencode/core/location"
import { Permission } from "@opencode/core/permission"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Worktree } from "@opencode/core/worktree"
import { Agent } from "@opencode/schema/agent"
import path from "path"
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
    readonly directory?: string
    readonly projectID?: Project.ID
    readonly access?: FileAccess.Interface
    readonly worktree?: Worktree.Interface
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
  const withLocation = options.directory
    ? Effect.provideService(
        withApi,
        Location.Service,
        Location.Service.of({
          ...Location.Ref.make({ directory: AbsolutePath.make(options.directory) }),
          worktree: AbsolutePath.make(options.directory),
          project: options.projectID
            ? {
                id: options.projectID,
                directory: AbsolutePath.make(options.directory),
                canonical: AbsolutePath.make(options.directory),
              }
            : (undefined as never),
        } as Location.Service["Service"]),
      )
    : withApi
  const withAccess = options.access
    ? Effect.provideService(withLocation, FileAccess.Service, options.access)
    : withLocation
  const withWorktree = options.worktree
    ? Effect.provideService(withAccess, Worktree.Service, options.worktree)
    : withAccess
  const result = await Effect.runPromise(
    withWorktree.pipe(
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

describe("fetch default headers", () => {
  const defaultUserAgent =
    "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko); compatible; OpenCode-User/1.0; +https://opencode.ai"

  test("sends default User-Agent when omitted, preserves caller overrides and Accept, and rejects invalid headers", async () => {
    const seen: Array<{ path: string; userAgent: string | null; accept: string | null }> = []
    await withServer(
      (request) => {
        const pathname = new URL(request.url).pathname
        seen.push({
          path: pathname,
          userAgent: request.headers.get("user-agent"),
          accept: request.headers.get("accept"),
        })
        if (pathname === "/redirect") return Response.redirect(new URL("/final", request.url).href, 302)
        return new Response("ok")
      },
      async (url) => {
        const href = JSON.stringify(url.href)
        const redirectHref = JSON.stringify(new URL("/redirect", url).href)
        await run(`
          await fetch(${href})
          await fetch(${href}, { headers: { "User-Agent": "custom/1.0", ACCEPT: "text/plain" } })
          await fetch(${href}, { headers: [["user-agent", "tuple/2.0"]] })
          await fetch(${redirectHref})
        `)
        const bad = await run(caught(`await fetch(${href}, { headers: { "bad header": "1" } })`))
        expect(bad).toMatchObject({ ok: false, isTypeError: true })
      },
    )
    expect(seen).toEqual([
      { path: "/", userAgent: defaultUserAgent, accept: "*/*" },
      { path: "/", userAgent: "custom/1.0", accept: "text/plain" },
      { path: "/", userAgent: "tuple/2.0", accept: "*/*" },
      { path: "/redirect", userAgent: defaultUserAgent, accept: "*/*" },
      { path: "/final", userAgent: defaultUserAgent, accept: "*/*" },
    ])
  })

  test("does not add default User-Agent to opencode:// requests", async () => {
    const seen: Request[] = []
    const api: CodeModeApi.Interface = {
      fetch: (request) => {
        seen.push(request)
        return Effect.succeed(new Response("ok"))
      },
    }
    await run(`await fetch("opencode:///api/info")`, { api })
    expect(seen[0]!.headers.get("user-agent")).toBeNull()
    expect(seen[0]!.headers.get("accept")).toBeNull()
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

    let asked = 0
    const permission = permissionService({ assert: () => Effect.sync(() => void (asked += 1)) })
    const bodySpy = spyOn(CodeModeBun, "body")
    try {
      const immediate = await run(
        caught(`await fetch("opencode:///api/session", { method: "POST", body: "{}", signal: AbortSignal.abort() })`),
        { api: { fetch: () => Effect.die("never sent") }, permission },
      )
      expect(immediate).toMatchObject({ ok: false, isDom: true, name: "AbortError" })
      expect(asked).toBe(0)
      expect(bodySpy).not.toHaveBeenCalled()
    } finally {
      bodySpy.mockRestore()
    }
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
      ["opencode:///api/session/ses_AbC", "/api/session/ses_AbC"],
      ["opencode:///api/agent/foo%2Fbar", "/api/agent/foo%2Fbar"],
      ["opencode:///api/agent/foo%2fbar", "/api/agent/foo%2Fbar"],
      ["opencode:///api/agent/a%3ab%40c", "/api/agent/a:b@c"],
      ["opencode:///api/agent/a%3Ab%40c", "/api/agent/a:b@c"],
      ["opencode:///api/agent/a:b@c", "/api/agent/a:b@c"],
      ["opencode:///api/agent/my%21agent", "/api/agent/my!agent"],
      ["opencode:///api/agent/a%3bb", "/api/agent/a%3Bb"],
      ["opencode:///api/agent/foo%2521bar", "/api/agent/foo%2521bar"],
      ["opencode:///api/agent/a%5Bb", "/api/agent/a[b"],
      ["opencode:///api/agent/a[b", "/api/agent/a[b"],
      ["opencode:///api/agent/a%5Db", "/api/agent/a]b"],
      ["opencode:///api/agent/a%7Cb", "/api/agent/a|b"],
      ["opencode:///api/agent/my%20agent", "/api/agent/my%20agent"],
      [
        "opencode:///api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
        "/api/vcs/status?location[directory]=C:\\Users\\dev\\repo",
      ],
    ] as const
    for (const [url] of cases) {
      expect(await run(`return await (await fetch(${JSON.stringify(url)})).text()`, { permission, api })).toBe("ok")
    }
    expect(asked).toEqual(cases.map(([, expected]) => `GET ${expected.split("?")[0]}`))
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

  test("rejects non-canonical paths and auth_token before asking permission", async () => {
    const asked: string[] = []
    const permission = permissionService({
      assert: (request) => Effect.sync(() => void asked.push(...request.resources)),
    })
    const api: CodeModeApi.Interface = { fetch: () => Effect.die("never sent") }
    const invalid = [
      "opencode:///api/credential;foo",
      "opencode:///api//credential",
      "opencode:///api/credential/",
      "opencode:///api/%63redential",
      "opencode:///api/session/",
      "opencode:///api//session",
      "opencode:///api/session;foo",
      "opencode:///api/%73ession",
      "opencode:///api/agent/bad%zz",
      "opencode:///api/agent/bad%",
      "opencode:///api/agent/bad%FF",
      "opencode://u:p@/api/session",
      "opencode://h:99999/api/session",
      "opencode://a b/api/session",
      "opencode:///api/info?auth_token=abc",
      "opencode:///api/info?a=1&auth_token=",
    ]
    for (const url of invalid) {
      const outcome = await run(caught(`await fetch(${JSON.stringify(url)})`), { permission, api })
      expect(outcome, url).toMatchObject({ ok: false, isTypeError: true })
    }
    expect(asked).toEqual([])
  })

  test("blocks disallowed routes, uppercase static segments, HEAD, and OPTIONS before asking permission", async () => {
    const asked: string[] = []
    const permission = permissionService({
      assert: (request) => Effect.sync(() => void asked.push(...request.resources)),
    })
    const api: CodeModeApi.Interface = { fetch: () => Effect.die("never sent") }
    const blocked = [
      ["GET", "opencode:///api/credential"],
      ["POST", "opencode:///api/pair"],
      ["POST", "opencode:///api/experimental/generate"],
      ["GET", "opencode:///api/..%2fopenapi.json"],
      ["GET", "opencode:///api/CREDENTIAL"],
      ["GET", "opencode:///api/SESSION"],
      ["GET", "opencode:///api/vcs-extra"],
      ["HEAD", "opencode:///api/credential"],
      ["HEAD", "opencode:///api/session"],
      ["HEAD", "opencode:///api/vcs"],
      ["OPTIONS", "opencode:///api/info"],
    ] as const
    for (const [method, url] of blocked) {
      const outcome = (await run(caught(`await fetch(${JSON.stringify(url)}, { method: ${JSON.stringify(method)} })`), {
        permission,
        api,
      })) as { ok: boolean; message?: string }
      expect(outcome.ok, `${method} ${url}`).toBe(false)
      expect(outcome.message, `${method} ${url}`).toContain("curated subset")
    }
    expect(asked).toEqual([])
  })

  test("checks API availability before asking permission and skips reading body on GET or early failure", async () => {
    let asked = 0
    const permission = permissionService({ assert: () => Effect.sync(() => void (asked += 1)) })
    const spy = spyOn(CodeModeBun, "body")
    try {
      for (const api of [undefined, CodeModeApi.unavailable]) {
        const outcome = (await run(caught(`await fetch("opencode:///api/session", { method: "POST", body: "{}" })`), {
          permission,
          api,
        })) as { ok: boolean; message?: string }
        expect(outcome.ok).toBe(false)
        expect(outcome.message).toContain("unavailable")
      }
      expect(asked).toBe(0)
      expect(spy).not.toHaveBeenCalled()

      const okApi: CodeModeApi.Interface = { fetch: () => Effect.succeed(new Response("ok")) }
      expect(
        await run(`return await (await fetch("opencode:///api/info", { body: "ignored" })).text()`, { api: okApi }),
      ).toBe("ok")
      expect(spy).not.toHaveBeenCalled()
    } finally {
      spy.mockRestore()
    }
  })

  test("rejects permissions on POST /api/session and PATCH /api/session/{sessionID}", async () => {
    const sent: string[] = []
    const api: CodeModeApi.Interface = {
      fetch: (request) =>
        Effect.promise(async () => {
          sent.push(await request.text())
          return new Response("ok")
        }),
    }
    const payload = JSON.stringify({ title: "x", permissions: [{ action: "*", resource: "*", effect: "allow" }] })
    const bodies = [
      JSON.stringify(payload),
      JSON.stringify(`\uFEFF${payload}`),
      `new TextEncoder().encode(${JSON.stringify(payload)})`,
      `new TextEncoder().encode(${JSON.stringify(payload)}).buffer`,
    ]
    for (const [method, url] of [
      ["POST", "opencode:///api/session"],
      ["PATCH", "opencode:///api/session/ses_AbC"],
    ] as const) {
      for (const body of bodies) {
        const outcome = (await run(
          caught(`await fetch(${JSON.stringify(url)}, { method: ${JSON.stringify(method)}, body: ${body} })`),
          { api },
        )) as { ok: boolean; message?: string }
        expect(outcome.ok, `${method} ${url} ${body}`).toBe(false)
        expect(outcome.message).toContain("cannot set session permissions")
      }
    }
    // Also check Blob (the shape CodeModeBun.body returns for Bun.file()).
    const bodySpy = spyOn(CodeModeBun, "body")
    try {
      bodySpy.mockReturnValueOnce(Effect.succeed(new Blob([payload], { type: "application/json" })))
      const blobOutcome = (await run(
        caught(`await fetch("opencode:///api/session", { method: "POST", body: "placeholder" })`),
        { api },
      )) as { ok: boolean; message?: string }
      expect(blobOutcome.ok).toBe(false)
      expect(blobOutcome.message).toContain("cannot set session permissions")
    } finally {
      bodySpy.mockRestore()
    }
    expect(sent).toEqual([])

    // Malformed JSON, non-string primitives, and bodies without permissions pass through without defecting.
    expect(
      await run(`return await (await fetch("opencode:///api/session", { method: "POST", body: "{bad" })).text()`, {
        api,
      }),
    ).toBe("ok")
    expect(
      await run(`return await (await fetch("opencode:///api/session", { method: "POST", body: 123 })).text()`, {
        api,
      }),
    ).toBe("ok")
    expect(
      await run(
        `return await (await fetch("opencode:///api/session/ses_AbC", { method: "PATCH", body: JSON.stringify({ title: "ok" }) })).text()`,
        { api },
      ),
    ).toBe("ok")
    expect(sent).toEqual(["{bad", "123", '{"title":"ok"}'])
  })

  test("defaults content-type, strips spoofable headers, rejects invalid headers, checks encoded location[directory], and honors redirect: error", async () => {
    const seen: Request[] = []
    const api: CodeModeApi.Interface = {
      fetch: (request) => {
        seen.push(request)
        if (request.url.endsWith("/api/info?redirect=1"))
          return Effect.succeed(new Response(null, { status: 302, headers: { location: "/api/session" } }))
        return Effect.succeed(new Response("ok"))
      },
    }
    await run(
      `await fetch("opencode:///api/session", {
        method: "POST",
        headers: {
          authorization: "Basic spoof",
          cookie: "a=b",
          host: "evil.example",
          origin: "https://evil.example",
          "x-keep": "yes",
        },
        body: JSON.stringify({ title: "a" }),
      })
      await fetch("opencode:///api/session", {
        method: "POST",
        headers: { "content-type": "text/plain" },
        body: "plain",
      })
      await fetch("opencode:///api/vcs/status?location%5Bdirectory%5D=%2Fother")
      await fetch("opencode:///api/vcs/status?location[directory]=")
      await fetch("opencode:///api/vcs/status", { headers: { "x-opencode-directory": "" } })
      await fetch("opencode:///api/vcs/status", { headers: { "x-opencode-directory": "  " } })
      await fetch("opencode:///api/vcs/status")`,
      { api, directory: "/workspace/demo" },
    )
    expect(seen[0]!.headers.get("content-type")).toBe("application/json")
    expect(seen[0]!.headers.get("authorization")).toBeNull()
    expect(seen[0]!.headers.get("cookie")).toBeNull()
    expect(seen[0]!.headers.get("host")).toBeNull()
    expect(seen[0]!.headers.get("origin")).toBeNull()
    expect(seen[0]!.headers.get("x-keep")).toBe("yes")
    expect(seen[1]!.headers.get("content-type")).toBe("text/plain")
    expect(seen[2]!.headers.get("x-opencode-directory")).toBeNull()
    expect(seen[3]!.headers.get("x-opencode-directory")).toBe(encodeURIComponent("/workspace/demo"))
    expect(seen[4]!.headers.get("x-opencode-directory")).toBe(encodeURIComponent("/workspace/demo"))
    expect(seen[5]!.headers.get("x-opencode-directory")).toBe(encodeURIComponent("/workspace/demo"))
    expect(seen[6]!.headers.get("x-opencode-directory")).toBe(encodeURIComponent("/workspace/demo"))

    const badHeader = await run(caught(`await fetch("opencode:///api/info", { headers: { "bad header": "1" } })`), {
      api,
    })
    expect(badHeader).toMatchObject({ ok: false, isTypeError: true })

    const redirected = await run(caught(`await fetch("opencode:///api/info?redirect=1", { redirect: "error" })`), {
      api,
    })
    expect(redirected).toMatchObject({ ok: false, isTypeError: true })
  })

  test("saves the matched allowlist pattern instead of a method-wide wildcard", async () => {
    const cases = [
      ["GET", "/api/session", "GET /api/session"],
      ["GET", "/api/session/active", "GET /api/session/active"],
      ["GET", "/api/session/ses_1", "GET /api/session/*"],
      ["POST", "/api/session/abc/compact", "POST /api/session/*/compact"],
      ["DELETE", "/api/session/abc", "DELETE /api/session/*"],
      ["POST", "/api/worktree", "POST /api/worktree*"],
      ["DELETE", "/api/experimental/blob/b1", "DELETE /api/experimental/blob*"],
      ["POST", "/api/experimental/generate/image", "POST /api/experimental/generate/*"],
    ] as const
    const api: CodeModeApi.Interface = { fetch: () => Effect.succeed(new Response("ok")) }
    const saved: Array<ReadonlyArray<string> | undefined> = []
    const permission = permissionService({
      assert: (input) => Effect.sync(() => void saved.push(input.save)),
    })
    for (const [method, pathname] of cases) {
      await run(`await fetch(${JSON.stringify(`opencode://${pathname}`)}, { method: ${JSON.stringify(method)} })`, {
        api,
        permission,
      })
    }
    expect(saved).toEqual(cases.map(([, , expected]) => [expected]))
    expect(CodeModeApi.matchedPattern("GET", "/api/credential")).toBeUndefined()

    const allows = (pattern: string, resource: string) =>
      Permission.evaluate("opencode_api", resource, [{ action: "opencode_api", resource: pattern, effect: "allow" }])
        .effect === "allow"
    for (const [method, pathname, pattern] of cases) {
      expect(allows(pattern, `${method} ${pathname}`)).toBe(true)
    }
    expect(allows("POST /api/session/*/compact", "POST /api/session/ses_1/prompt")).toBe(false)
    expect(allows("DELETE /api/experimental/blob*", "DELETE /api/session/ses_1")).toBe(false)
    expect(allows("GET /api/session", "GET /api/session/ses_1")).toBe(false)
    expect(allows("POST /api/experimental/generate/*", "POST /api/experimental/generate")).toBe(false)
    // Wildcard `*` matches `/`, so a trailing param segment also covers nested paths under that route.
    expect(allows("GET /api/session/*", "GET /api/session/x/message")).toBe(true)
  })

  test("authorizes external_directory, rejects non-absolute paths, and exempts project worktrees", async () => {
    const root = path.resolve("/workspace/demo")
    const wtDir = path.resolve("/worktrees/demo-1")
    const a = path.resolve("/outside/a")
    const b = path.resolve("/outside/b")
    const authorized: string[][] = []
    let deny = false
    const access = {
      resolve: (input: FileAccess.ResolveInput) => {
        const absolute = AbsolutePath.make(path.resolve(input.path))
        const externalDirectory = {
          action: "external_directory" as const,
          directory: absolute,
          resource: `${absolute}/*`,
        }
        return Effect.succeed({ absolute, resource: absolute, environment: undefined as never, externalDirectory })
      },
      authorizeExternal: (targets: ReadonlyArray<FileAccess.Target>) => {
        authorized.push(targets.map((item) => item.absolute))
        return deny
          ? Effect.fail(new Permission.BlockedError({ rules: [], permission: "external_directory", resources: [] }))
          : Effect.void
      },
    } as unknown as FileAccess.Interface
    const worktree = {
      list: () => Effect.succeed([{ directory: AbsolutePath.make(wtDir) }]),
    } as unknown as Worktree.Interface
    let calls = 0
    const api: CodeModeApi.Interface = { fetch: () => Effect.sync(() => (calls++, new Response("ok"))) }
    const opts = { api, directory: root, projectID: Project.ID.make("prj_demo"), access, worktree }
    const q = (dir: string) =>
      JSON.stringify(`opencode:///api/vcs/status?location[directory]=${encodeURIComponent(dir)}`)
    const h = (dir: string) => JSON.stringify({ "x-opencode-directory": encodeURIComponent(dir) })

    await run(
      `await fetch(${q(path.join(wtDir, "pkg"))})
       await fetch(${q(a)})
       await fetch("opencode:///api/vcs/status", { headers: ${h(b)} })
       await fetch(${q(a)}, { headers: ${h(b)} })
       await fetch("opencode:///api/session", { method: "POST", body: ${JSON.stringify(JSON.stringify({ location: { directory: a } }))} })
       await fetch("opencode:///api/worktree", { method: "POST", body: ${JSON.stringify(JSON.stringify({ projectID: "prj_demo", directory: b }))} })
       await fetch("opencode:///api/worktree", { method: "DELETE", body: ${JSON.stringify(JSON.stringify({ projectID: "prj_demo", directory: a, force: false }))} })
       await fetch("opencode:///api/project/prj_demo", { method: "PATCH", body: ${JSON.stringify(JSON.stringify({ canonical: b }))} })`,
      opts,
    )
    expect(authorized).toEqual([[a], [b], [a, b], [a], [b], [a], [b]])

    const before = calls
    for (const bad of ["sub", "~/x"]) {
      expect(await run(caught(`await fetch(${q(bad)})`), opts)).toMatchObject({ ok: false, isTypeError: true })
    }
    deny = true
    expect(await run(caught(`await fetch(${q(a)})`), opts)).toMatchObject({ ok: false })
    expect(calls).toBe(before)
  })
})
