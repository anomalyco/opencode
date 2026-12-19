export * as OauthLoopback from "./loopback.js"

import { Deferred, Effect, Exit } from "effect"
import type { IncomingMessage, ServerResponse } from "node:http"
import type { AddressInfo } from "node:net"
import { OauthCallbackPage } from "./page.js"
import { OauthRedirect } from "./redirect.js"

export interface Pkce {
  readonly verifier: string
  readonly challenge: string
}

/** Generates a random base64url token for OAuth state, nonce, or PKCE verifiers. */
export const random = (bytes = 32) => Buffer.from(crypto.getRandomValues(new Uint8Array(bytes))).toString("base64url")

/** Generates a login's PKCE verifier and its S256 challenge for the authorization endpoint. */
export const pkce = (bytes = 32) =>
  Effect.gen(function* () {
    const verifier = random(bytes)
    const challenge = Buffer.from(
      yield* Effect.promise(() => crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))),
    ).toString("base64url")
    return { verifier, challenge } satisfies Pkce
  })

export interface LoopbackOptions {
  /** Handles each request the browser makes to the callback listener. */
  readonly handler: (request: IncomingMessage, response: ServerResponse) => void
  /** Port to bind, or 0 for an ephemeral one. */
  readonly port: number
  /** Interface to bind. Defaults to 127.0.0.1. */
  readonly host?: string
  /** A port another process holds now falls back to this one, and the login registers its redirect again. */
  readonly fallbackPort?: number
  /** The message for a preferred port another process holds; without one the listen error passes through. */
  readonly inUse?: (port: number) => string
  /** Also drop connections the browser left open: Bun keeps an unanswered callback response pending. */
  readonly closeConnections?: boolean
}

/**
 * Listens for one OAuth login's browser callback, closing the server when the login's scope ends. `node:http` loads
 * lazily, so runtimes without a loopback listener (workerd) never evaluate it.
 */
export const listenLoopback = (options: LoopbackOptions) =>
  Effect.gen(function* () {
    const { createServer } = yield* Effect.promise(() => import("node:http"))
    const server = createServer(options.handler)
    // Registered before listening so an interrupt between `listen` and "listening" still closes the port.
    yield* Effect.addFinalizer(() =>
      Effect.callback<void>((resume) => {
        if (!server.listening) {
          server.close()
          resume(Effect.void)
          return
        }
        server.close(() => resume(Effect.void))
        if (options.closeConnections) {
          server.closeAllConnections()
          return
        }
        server.closeIdleConnections()
      }),
    )
    const listen = (port: number) =>
      Effect.callback<number, Error>((resume) => {
        const onError = (error: Error) => resume(Effect.fail(error))
        server.once("error", onError)
        server.listen(port, options.host ?? "127.0.0.1", () => {
          server.off("error", onError)
          resume(Effect.succeed((server.address() as AddressInfo).port))
        })
      })
    const port = yield* listen(options.port).pipe(
      Effect.catch((error) => {
        if (options.fallbackPort !== undefined) return listen(options.fallbackPort)
        const message = addressInUse(error) ? options.inUse?.(options.port) : undefined
        return Effect.fail(message === undefined ? error : new Error(message))
      }),
    )
    return { port }
  })

/** Answers the browser's pending callback request with the login's outcome, once the exchange is complete. */
export const answer = (response: ServerResponse | undefined, provider: string, error?: string) =>
  Effect.sync(() =>
    response
      ?.writeHead(error ? 400 : 200, { "Content-Type": "text/html" })
      .end(error ? OauthCallbackPage.error(error, { provider }) : OauthCallbackPage.success({ provider })),
  )

export interface CodeCallback {
  readonly code: string
  readonly params: URLSearchParams
  readonly response?: ServerResponse
}

export interface CodeFlowOptions {
  /** Display name rendered on `OauthCallbackPage`. */
  readonly provider: string
  /** Callback path registered with the provider. Defaults to `"/callback"`. */
  readonly path?: string
  /** Port to bind, or 0 for an ephemeral one. Defaults to 0. */
  readonly port?: number
  /** Interface to bind. Defaults to `"127.0.0.1"`. */
  readonly host?: string
  /** Error message when a fixed port is already bound. */
  readonly inUse?: (port: number) => string
  /** Reject mismatched state with plain 400 without failing the pending login. */
  readonly ignoreStateMismatch?: boolean
  /** Custom callback parameter validator returning an error message when invalid. */
  readonly error?: (params: URLSearchParams, state: string) => string | undefined
  /** Selects the cancelled callback page instead of the error page. */
  readonly cancelled?: (params: URLSearchParams, state: string) => boolean
}

/**
 * Runs a standard PKCE authorization-code loopback listener, holding the browser's GET callback open until the token
 * exchange completes, rejecting duplicate callbacks with 409, and supporting pasted redirect URLs.
 */
export const codeFlow = (options: CodeFlowOptions) =>
  Effect.gen(function* () {
    const host = options.host ?? "127.0.0.1"
    const path = options.path ?? "/callback"
    const generated = yield* pkce()
    const state = random()
    // `response` is the browser's pending callback request; a pasted redirect has none.
    const pending = yield* Deferred.make<CodeCallback, Error>()
    const checkError = options.error ?? defaultCallbackError
    const isCancelled =
      options.cancelled ??
      ((params: URLSearchParams, expected: string) =>
        params.get("state") === expected && params.get("error") === "access_denied")
    const { port } = yield* listenLoopback({
      port: options.port ?? 0,
      host,
      inUse: options.inUse,
      closeConnections: true,
      handler: (request, response) => {
        const url = new URL(request.url ?? "/", `http://${host}`)
        if (request.method !== "GET" || url.pathname !== path) {
          response.writeHead(404).end()
          return
        }
        if (options.ignoreStateMismatch && url.searchParams.get("state") !== state) {
          response.writeHead(400).end("Invalid OAuth state")
          return
        }
        const error = checkError(url.searchParams, state)
        if (error) {
          response
            .writeHead(400, { "Content-Type": "text/html" })
            .end(
              isCancelled(url.searchParams, state)
                ? OauthCallbackPage.cancelled({ provider: options.provider })
                : OauthCallbackPage.error(error, { provider: options.provider }),
            )
          Deferred.doneUnsafe(pending, Exit.fail(new Error(error)))
          return
        }
        if (
          !Deferred.doneUnsafe(
            pending,
            Exit.succeed({ code: url.searchParams.get("code") ?? "", params: url.searchParams, response }),
          )
        )
          response.writeHead(409).end("OAuth callback already received")
      },
    })
    const redirect = `http://${host}:${port}${path}`
    const callback = <A, E, R>(exchange: (received: CodeCallback) => Effect.Effect<A, E, R>) =>
      Effect.gen(function* () {
        const received = yield* Deferred.await(pending)
        const respond = (error?: string) => answer(received.response, options.provider, error)
        return yield* exchange(received).pipe(
          Effect.tap(() => respond()),
          Effect.tapError((error) =>
            respond(error instanceof Error ? error.message : `${options.provider} sign-in failed`),
          ),
          // Bun's server.closeAllConnections() leaves an unanswered callback response pending.
          Effect.onInterrupt(() => Effect.sync(() => received.response?.destroy())),
        )
      })
    const submit = options.error
      ? (pasted: string) =>
          OauthRedirect.pasted(pasted, state).pipe(
            Effect.flatMap((result) => {
              const error = checkError(result.params, state)
              return error
                ? Deferred.fail(pending, new Error(error))
                : Deferred.succeed(pending, { code: result.params.get("code") ?? "", params: result.params })
            }),
            Effect.asVoid,
          )
      : OauthRedirect.submit({ state, callback: pending, received: (code, params) => ({ code, params }) })
    return {
      verifier: generated.verifier,
      challenge: generated.challenge,
      state,
      port,
      redirect,
      callback,
      submit,
    }
  })

function defaultCallbackError(params: URLSearchParams, state: string) {
  if (params.get("state") !== state) return "Invalid OAuth state"
  if (params.has("error")) return params.get("error_description") || params.get("error") || "Authorization denied"
  return params.get("code")?.trim() ? undefined : "Missing authorization code"
}

const addressInUse = (error: unknown) =>
  typeof error === "object" && error !== null && "code" in error && error.code === "EADDRINUSE"
