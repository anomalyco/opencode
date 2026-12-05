export * as CodeModeFetch from "./fetch.js"

import { Extension, Host } from "@opencode/codemode"
import { isRecord } from "@opencode/util/record"
import { Effect, Option } from "effect"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { CodeModeApi } from "./api.js"
import { CodeModeBun } from "./bun.js"
import { CodeModeExecution } from "./execution.js"

const TIMEOUT_MS = 30_000

type Init = {
  readonly method?: string
  readonly headers?: Record<string, string> | Array<[string, string]>
  readonly body?: string | Uint8Array<ArrayBuffer> | URLSearchParams | Blob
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
      !(init.body instanceof URLSearchParams) &&
      !(init.body instanceof Blob)
    )
      return yield* Effect.fail(
        new TypeError("A fetch body must be a string, a Uint8Array, URLSearchParams, or a file from Bun.file()."),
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
    const source = { type: "tool" as const, messageID: execution.messageID, id: execution.id }
    // The same rules as the webfetch tool, so a URL denied there is denied here.
    yield* permission
      .assert({
        action: "webfetch",
        resources: [url],
        save: Permission.site(url),
        metadata: display([input, init]),
        sessionID: execution.sessionID,
        agent: execution.agent,
        source,
      })
      .pipe(
        // The feedback is the user talking to the model, so it must reach the program as the error's message.
        Effect.catchTag("Permission.CorrectedError", (error) =>
          Effect.fail(new Error(`The user rejected fetching ${url}: ${error.feedback}`)),
        ),
      )
    // Redirects are followed here so each new URL meets the same deny rules as the webfetch tool's hops.
    const check = (next: string) =>
      permission.assertNotDenied({
        action: "webfetch",
        resources: [next],
        metadata: { ...display([next, init]), redirectedFrom: url },
        sessionID: execution.sessionID,
        agent: execution.agent,
        source,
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
      if (!redirectStatuses.has(response.status) || location === null)
        return watchedResponse(response, redirects > 0, execution.runID, execution.signal)
      yield* Effect.tryPromise({ try: async () => response.body?.cancel(), catch: (error) => error })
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

export const MAX_REDIRECTS = 20
const redirectStatuses = new Set([301, 302, 303, 307, 308])

// No timeout: the request runs in this process and ends with the execute call.
const fetchOpencode = (url: string, init: Init) =>
  Effect.gen(function* () {
    const execution = yield* CodeModeExecution.Service
    const permission = yield* Permission.Service
    const path = yield* CodeModeApi.path(url, execution.sessionID)
    const api = Option.getOrElse(yield* Effect.serviceOption(CodeModeApi.Service), () => CodeModeApi.unavailable)
    const method = (init.method ?? "GET").toUpperCase()
    const source = { type: "tool" as const, messageID: execution.messageID, id: execution.id }
    // The call is checked as the `opencode api` command that would make it, so shell rules for that command cover it
    // too, and saving approval saves what the shell tool saves for it.
    yield* permission
      .assert({
        action: "shell",
        resources: [`opencode api ${method.toLowerCase()} ${path}`],
        save: ["opencode *"],
        metadata: display([url, init]),
        sessionID: execution.sessionID,
        agent: execution.agent,
        source,
      })
      .pipe(
        Effect.catchTag("Permission.CorrectedError", (error) =>
          Effect.fail(new Error(`The user rejected fetching ${url}: ${error.feedback}`)),
        ),
      )
    const headers = new Headers(init.headers)
    // Without a directory the server would answer for its own default Location, not the session's.
    const location = yield* Effect.serviceOption(Location.Service)
    if (Option.isSome(location) && !headers.has("x-opencode-directory") && !path.includes("location[directory]="))
      headers.set("x-opencode-directory", encodeURIComponent(location.value.directory))
    const response = yield* api.fetch(
      new Request(new URL(path, "http://opencode.local").href, {
        method,
        headers,
        body: method === "GET" || method === "HEAD" ? undefined : init.body,
        signal: execution.signal,
      }),
    )
    return watchedResponse(response, false, execution.runID, execution.signal)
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

/** A response whose `response` is watched only when psychoscript reads it, after the Effect that fetched it ended. */
const watchedResponse = (response: Response, redirected: boolean, runID: string | undefined, signal: AbortSignal) => {
  const result = new Extension.StreamingResponse(response, redirected)
  Object.defineProperty(result, "response", {
    configurable: true,
    get: () => watch(runID, response, signal),
  })
  return result
}

/**
 * A fetch response's body is live host state that a snapshot cannot keep: psychoscript saves the response's methods
 * as lost. A response the program still holds is given as a proxy, so `suspend` can tell it apart from one the
 * program dropped, whose body may still be alive in the host.
 */
const liveResponses = new Map<string, Set<WeakRef<Response>>>()
// The body methods read the whole body, which may leave its stream locked in some Bun versions.
const fullyRead = new WeakSet<Response>()
const targets = new WeakMap<Response, Response>()

const liveBody = (response: Response) => {
  const target = targets.get(response) ?? response
  const body = target.body
  return body !== null && !fullyRead.has(target) && (!target.bodyUsed || body.locked)
}

const handler = (target: Response, runID: string, signal: AbortSignal): ProxyHandler<Response> => ({
  get(_, key) {
    if (key === "clone")
      return () => {
        const copy = target.clone()
        // Bun's fetch and undici name Response differently; the object a clone gives is the same shape.
        return watch(runID, copy as Response, signal)
      }
    if (key === "text" || key === "json" || key === "bytes" || key === "arrayBuffer") fullyRead.add(target)
    const value = (target as unknown as Record<PropertyKey, unknown>)[key]
    return typeof value === "function" ? value.bind(target) : value
  },
})

/** A response that remembers each clone, so one the program keeps is tracked too. */
const watch = (runID: string | undefined, response: Response, signal: AbortSignal) => {
  if (runID === undefined || signal.aborted || !liveBody(response)) return response
  const watched: Response = new Proxy(response, handler(response, runID, signal))
  targets.set(watched, response)
  const known = liveResponses.get(runID)
  const tracked = known ?? new Set<WeakRef<Response>>()
  if (known === undefined) {
    liveResponses.set(runID, tracked)
    // The run ended: a resume in this process tracks its own responses.
    signal.addEventListener(
      "abort",
      () => {
        if (liveResponses.get(runID) === tracked) liveResponses.delete(runID)
      },
      { once: true },
    )
  }
  tracked.add(new WeakRef(watched))
  return watched
}

/** Whether any run still watches a response whose body can deliver data, whether or not the script still holds it. */
export const hasWatchedResponse = () => {
  for (const tracked of liveResponses.values()) {
    for (const ref of tracked) {
      const response = ref.deref()
      if (response !== undefined && liveBody(response)) return true
    }
  }
  return false
}

/** Whether a run holds a fetch response whose body can still deliver data, which a snapshot cannot keep. */
export const holdsLiveResponse = (runID: string) => {
  const tracked = liveResponses.get(runID)
  if (tracked === undefined) return false
  const holding = new Set<WeakRef<Response>>()
  for (const ref of tracked) {
    const response = ref.deref()
    if (response !== undefined && liveBody(response)) holding.add(ref)
  }
  if (holding.size === 0) liveResponses.delete(runID)
  else liveResponses.set(runID, holding)
  return holding.size > 0
}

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
