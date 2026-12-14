export * as CodeModeFetch from "./fetch.js"

import { Extension, Host } from "@opencode/codemode"
import { isRecord } from "@opencode/util/record"
import { Effect, Option, Result } from "effect"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { CodeModeApi } from "./api.js"
import { CodeModeBun } from "./bun.js"
import { CodeModeExecution } from "./execution.js"

const TIMEOUT_MS = 30_000

type Init = {
  readonly method?: string
  readonly headers?: Record<string, string> | Array<[string, string]>
  readonly body?: string | Uint8Array<ArrayBuffer> | ArrayBuffer | URLSearchParams | Blob
  readonly redirect?: "follow" | "manual" | "error"
}

const fetch = (input: string | URL, given: Init = {}) =>
  Effect.gen(function* () {
    // A BunFile reaches here as a plain copy, which `globalThis.fetch` would send as "[object Object]", as it would any
    // other object, such as a response or its stream.
    const init: Init = { ...given, body: yield* CodeModeBun.body(given.body) }
    if (
      typeof init.body === "object" &&
      init.body !== null &&
      !(init.body instanceof Uint8Array) &&
      !(init.body instanceof ArrayBuffer) &&
      !(init.body instanceof URLSearchParams) &&
      !(init.body instanceof Blob)
    )
      return yield* Effect.fail(
        new TypeError(
          "A fetch body must be a string, a Uint8Array, an ArrayBuffer, URLSearchParams, or a file from Bun.file().",
        ),
      )
    // Rules match the URL as written. The fragment is never sent, and would keep a rule for the exact URL from
    // matching.
    const url = String(input).split("#")[0]
    const parsed = URL.parse(url)
    if (parsed?.protocol === "file:")
      return yield* Effect.fail(new Error("fetch cannot be used for filesystem access."))
    // Rules match the URL, so `https://user@evil.com` would slip past a rule for `https://evil.com/*`.
    if (parsed?.username || parsed?.password)
      return yield* Effect.fail(new TypeError("fetch cannot be used with credentials in the URL."))
    if (parsed?.protocol === "opencode:") return yield* fetchOpencode(url, init)
    const execution = yield* CodeModeExecution.Service
    const permission = yield* Permission.Service
    // The same rules as the webfetch tool, so a URL denied there is denied here.
    yield* ask(permission, url, {
      action: "webfetch",
      resources: [url],
      save: Permission.site(url),
      metadata: display([input, init]),
      ...Permission.invocation(execution),
    })
    // Redirects are followed here so each new URL meets the same deny rules as the webfetch tool's hops. A "manual"
    // redirect returns the redirect response itself, as Bun's and Node's fetch do.
    const check = (next: string) =>
      permission.assertNotDenied({
        action: "webfetch",
        resources: [next],
        metadata: { ...display([next, init]), redirectedFrom: url },
        ...Permission.invocation(execution),
      })
    const signal = AbortSignal.any([execution.signal, AbortSignal.timeout(TIMEOUT_MS)])
    let target = url
    let request = init
    for (let redirects = 0; ; redirects++) {
      const response = yield* Effect.tryPromise({
        try: () => globalThis.fetch(target, { ...request, redirect: "manual", signal }),
        catch: (error) => error,
      })
      const location = response.headers.get("location")
      if (!redirectStatuses.has(response.status) || location === null || init.redirect === "manual")
        return streamingResponse(response, redirects > 0)
      yield* Effect.tryPromise({ try: async () => response.body?.cancel(), catch: (error) => error })
      if (init.redirect === "error")
        return yield* Effect.fail(new TypeError(`fetch got a redirect from ${target} with redirect: "error".`))
      if (redirects >= MAX_REDIRECTS)
        return yield* Effect.fail(new Error(`Too many redirects (more than ${MAX_REDIRECTS})`))
      const next = new URL(location, target)
      if (next.protocol !== "http:" && next.protocol !== "https:")
        return yield* Effect.fail(new Error(`fetch cannot follow a redirect to ${next.protocol} URLs.`))
      if (next.username || next.password)
        return yield* Effect.fail(new Error("fetch cannot follow a redirect with credentials in the URL."))
      next.hash = ""
      yield* check(next.href)
      request = redirected(request, response.status, target, next)
      target = next.href
    }
  })

// The feedback is the user talking to the model, so it must reach the program as the error's message.
const ask = (permission: Permission.Interface, url: string, request: Parameters<Permission.Interface["assert"]>[0]) =>
  permission
    .assert(request)
    .pipe(
      Effect.catchTag("Permission.CorrectedError", (error) =>
        Effect.fail(new Error(`The user rejected fetching ${url}: ${error.feedback}`)),
      ),
    )

const MAX_REDIRECTS = 20
const redirectStatuses = new Set([301, 302, 303, 307, 308])

const isAutomationReadPath = (raw: string) => {
  const parsed = new URL(raw, "http://opencode.local")
  const pathname = parsed.pathname
  const allowed =
    pathname === "/api/session" ||
    pathname.startsWith("/api/session/") ||
    pathname === "/api/experimental/automation" ||
    pathname.startsWith("/api/experimental/automation/")
  if (!allowed) return false
  // Prevent cross-project directory overrides via query parameters.
  for (const key of parsed.searchParams.keys()) {
    if (key === "directory" || key.startsWith("location[")) return false
  }
  return pathname.split("/").every((segment) => {
    const decoded = Result.try(() => decodeURIComponent(segment))
    if (Result.isFailure(decoded)) return false
    const value = decoded.success
    return value !== "." && value !== ".." && !value.includes("/") && !value.includes("\\")
  })
}

const authorizeOpencode = (
  permission: Permission.Interface,
  execution: typeof CodeModeExecution.Service.Service,
  url: string,
  init: Init,
  method: string,
  path: string,
) => {
  if (execution.automation !== undefined) {
    if ((method !== "GET" && method !== "HEAD") || !isAutomationReadPath(path))
      return Effect.fail(
        new Error(
          `Automation opencode:// fetch only allows GET/HEAD to /api/session/* and /api/experimental/automation/* without directory overrides (got ${method} ${path})`,
        ),
      )
    return ask(permission, url, {
      action: "opencode_api_read",
      resources: [path],
      metadata: display([url, init]),
      ...Permission.invocation(execution),
    })
  }
  // The call is checked as the `opencode api` command that would make it, so shell rules for that command cover it
  // too, and saving approval saves what the shell tool saves for it.
  return ask(permission, url, {
    action: "shell",
    resources: [`opencode api ${method.toLowerCase()} ${path}`],
    save: ["opencode *"],
    metadata: display([url, init]),
    ...Permission.invocation(execution),
  })
}

// No timeout: the request runs in this process and ends with the execute call.
const fetchOpencode = (url: string, init: Init) =>
  Effect.gen(function* () {
    const execution = yield* CodeModeExecution.Service
    const permission = yield* Permission.Service
    const path = yield* CodeModeApi.path(url)
    const api = Option.getOrElse(yield* Effect.serviceOption(CodeModeApi.Service), () => CodeModeApi.unavailable)
    const method = (init.method ?? "GET").toUpperCase()
    yield* authorizeOpencode(permission, execution, url, init, method, path)
    const headers = new Headers(init.headers)
    // Without a directory the server would answer for its own default Location, not the session's.
    // Automations always send their own Location header (ID-addressed session/automation reads and /api/session/active
    // remain server-wide reads on this process, gated by opencode_api_read).
    const location = yield* Effect.serviceOption(Location.Service)
    if (
      Option.isSome(location) &&
      (execution.automation !== undefined ||
        (!headers.has("x-opencode-directory") && !path.includes("location[directory]=")))
    )
      headers.set("x-opencode-directory", encodeURIComponent(location.value.directory))
    const response = yield* api.fetch(
      new Request(new URL(path, "http://opencode.local").href, {
        method,
        headers,
        body: method === "GET" || method === "HEAD" ? undefined : init.body,
        signal: execution.signal,
      }),
    )
    return streamingResponse(response, false)
  })

// The request a browser sends after a redirect: 303, and 301/302 after a POST, become a GET without a body, and
// credentials are not sent to another origin.
const redirected = (request: Init, status: number, from: string, to: URL): Init => {
  const method = request.method?.toUpperCase() ?? "GET"
  const toGet = status === 303 ? method !== "HEAD" : (status === 301 || status === 302) && method === "POST"
  const headers = new Headers(request.headers)
  if (toGet)
    ["content-type", "content-length", "content-encoding", "content-language", "content-location"].forEach((name) =>
      headers.delete(name),
    )
  if (new URL(from).origin !== to.origin)
    ["authorization", "cookie", "proxy-authorization"].forEach((name) => headers.delete(name))
  return {
    method: toGet ? "GET" : request.method,
    headers: Array.from(headers),
    body: toGet ? undefined : request.body,
  }
}

/**
 * A fetch response's body is live host state that a snapshot cannot keep: psychoscript refuses to suspend a run whose
 * saved state would still reach the response, its body, or a reader or iterator taken from it, while the body can still
 * deliver data. It decides that from what the snapshot reaches, so a response the script dropped never blocks.
 */
const streamingResponse = (response: Response, redirected: boolean) =>
  new Extension.StreamingResponse(response, redirected)

export const extension = Extension.make({
  name: "fetch",
  globals: {
    fetch: Host.fn((args) => fetch(args[0] as string | URL, (args[1] ?? {}) as Init), {
      type: "async",
      // Only a GET or HEAD in flight is aborted and sent again when the run resumes; anything else is not retried,
      // so a run with one in flight cannot be suspended.
      idempotent: (args) => {
        const init = args[1]
        // fetch only accepts a string method, and a request with anything else may be a write it would reject. Never
        // treat one as a read: the suspend would abort it and a resume would send it again.
        if (isRecord(init) && init.method !== undefined && typeof init.method !== "string") return false
        const method = isRecord(init) && typeof init.method === "string" ? init.method.toUpperCase() : "GET"
        return method === "GET" || method === "HEAD"
      },
      takesFunctions: true,
    }),
  },
})

/** What to show for a fetch call: its method and URL. */
export const display = (args: ReadonlyArray<unknown>) => {
  const [input, init] = args
  const method = isRecord(init) && init.method !== undefined ? String(init.method).toUpperCase() : "GET"
  return { method, url: String(input) }
}
