export * as OauthLoopback from "./loopback.js"

import { Effect } from "effect"
import type { IncomingMessage, ServerResponse } from "node:http"
import type { AddressInfo } from "node:net"
import { OauthCallbackPage } from "./page.js"

/** Generates a login's PKCE verifier and its S256 challenge for the authorization endpoint. */
export const pkce = (bytes = 32) =>
  Effect.gen(function* () {
    const verifier = Buffer.from(crypto.getRandomValues(new Uint8Array(bytes))).toString("base64url")
    const challenge = Buffer.from(
      yield* Effect.promise(() => crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier))),
    ).toString("base64url")
    return { verifier, challenge }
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
      Effect.sync(() => {
        server.close()
        if (options.closeConnections) server.closeAllConnections()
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
export const answer = (response: ServerResponse | undefined, provider: string, error?: string, cancelled = false) =>
  Effect.sync(() =>
    response
      ?.writeHead(error ? 400 : 200, { "Content-Type": "text/html" })
      .end(
        !error
          ? OauthCallbackPage.success({ provider })
          : cancelled
            ? OauthCallbackPage.cancelled({ provider })
            : OauthCallbackPage.error(error, { provider }),
      ),
  )

const addressInUse = (error: unknown) =>
  typeof error === "object" && error !== null && "code" in error && error.code === "EADDRINUSE"
