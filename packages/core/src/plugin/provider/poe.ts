import { define } from "@opencode/plugin/effect/plugin"
import { Clock, Deferred, Effect, Exit, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { ServerResponse } from "node:http"
import { Credential } from "../../credential.js"
import { Integration } from "../../integration.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { OauthRedirect } from "../../oauth/redirect.js"

const integrationID = Integration.ID.make("poe")
const methodID = Integration.MethodID.make("browser")
const clientID = "client_728290227fc048cc9262091a1ea197ea"
const issuer = "https://poe.com"
const maxExpiry = 8_640_000_000_000_000
const Token = Schema.Struct({
  api_key: Schema.Trim.check(Schema.isNonEmpty(), Schema.isPattern(/^\S+$/)),
  api_key_expires_in: Schema.optional(Schema.NullOr(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)))),
})
const decodeError = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({ error: Schema.optional(Schema.String), error_description: Schema.optional(Schema.String) }),
  ),
)

export const PoePlugin = define({
  id: "opencode.provider.poe",
  effect: Effect.fn(function* (ctx) {
    const http = yield* HttpClient.HttpClient
    yield* ctx.integration.transform((editor) => {
      editor.method.update({
        integrationID,
        method: { id: methodID, type: "oauth", label: "Login with Poe (browser)" },
        // Poe-issued API keys remain usable until expiry, then require another login.
        refresh: (value) =>
          Clock.currentTimeMillis.pipe(
            Effect.flatMap((now) =>
              value.expires > now
                ? Effect.succeed(value)
                : Effect.fail(new Error("Poe API key expired. Log in with Poe again.")),
            ),
          ),
        authorize: () =>
          Effect.gen(function* () {
            const { verifier, challenge } = yield* OauthLoopback.pkce()
            const state = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url")
            // `response` is the browser's pending callback request; a pasted redirect has none.
            const callback = yield* Deferred.make<{ code: string; response?: ServerResponse }, Error>()
            const { port } = yield* OauthLoopback.listenLoopback({
              port: 0,
              closeConnections: true,
              handler: (request, response) => {
                const url = new URL(request.url ?? "/", "http://127.0.0.1")
                if (request.method !== "GET" || url.pathname !== "/callback") {
                  response.writeHead(404).end()
                  return
                }
                const error = callbackError(url.searchParams, state)
                if (error) {
                  response
                    .writeHead(400, { "Content-Type": "text/html" })
                    .end(
                      cancelled(url.searchParams, state)
                        ? OauthCallbackPage.cancelled({ provider: "Poe" })
                        : OauthCallbackPage.error(error, { provider: "Poe" }),
                    )
                  Deferred.doneUnsafe(callback, Exit.fail(new Error(error)))
                  return
                }
                if (
                  !Deferred.doneUnsafe(callback, Exit.succeed({ code: url.searchParams.get("code") ?? "", response }))
                )
                  response.writeHead(409).end("OAuth callback already received")
              },
            })
            const redirect = `http://127.0.0.1:${port}/callback`
            return {
              mode: "auto" as const,
              url: `${issuer}/oauth/authorize?${new URLSearchParams({
                response_type: "code",
                client_id: clientID,
                redirect_uri: redirect,
                scope: "apikey:create",
                code_challenge: challenge,
                code_challenge_method: "S256",
                state,
              }).toString()}`,
              instructions: "Complete authorization in your browser. This window will close automatically.",
              callback: Effect.gen(function* () {
                const request = yield* Deferred.await(callback)
                const respond = (error?: string) => OauthLoopback.answer(request.response, "Poe", error)
                return yield* exchangeCode(http, { code: request.code, redirect, verifier }).pipe(
                  Effect.tap(() => respond()),
                  Effect.tapError((error) => respond(error.message)),
                  // Bun's server.closeAllConnections() leaves an unanswered callback response pending.
                  Effect.onInterrupt(() => Effect.sync(() => request.response?.destroy())),
                )
              }),
              // Not `OauthRedirect.submit`: a pasted redirect also has to pass Poe's issuer check.
              submit: (pasted: string) =>
                OauthRedirect.pasted(pasted, state).pipe(
                  Effect.flatMap((result) => {
                    const error = callbackError(result.params, state)
                    return error
                      ? Deferred.fail(callback, new Error(error))
                      : Deferred.succeed(callback, { code: result.params.get("code") ?? "" })
                  }),
                  Effect.asVoid,
                ),
            }
          }),
      })
    })
  }),
})

function callbackError(params: URLSearchParams, state: string) {
  if (params.get("state") !== state) return "Invalid OAuth state"
  // Poe's client pins this issuer but does not require iss; its documented callbacks may omit it.
  if (params.has("iss") && params.get("iss") !== issuer) return "Invalid OAuth issuer"
  if (params.has("error")) {
    const detail = params.get("error_description") || params.get("error") || "Authorization denied"
    return detail.includes(state) ? "Poe authorization failed" : detail
  }
  return params.get("code")?.trim() ? undefined : "Missing authorization code"
}

// Only a redirect that passes callbackError's state and issuer checks shows the cancelled page.
function cancelled(params: URLSearchParams, state: string) {
  return (
    params.get("state") === state &&
    (!params.has("iss") || params.get("iss") === issuer) &&
    params.get("error") === "access_denied"
  )
}

function exchangeCode(http: HttpClient.HttpClient, input: { code: string; redirect: string; verifier: string }) {
  return Effect.gen(function* () {
    const response = yield* http
      .execute(
        HttpClientRequest.post("https://api.poe.com/token").pipe(
          HttpClientRequest.bodyUrlParams({
            grant_type: "authorization_code",
            client_id: clientID,
            code: input.code,
            redirect_uri: input.redirect,
            code_verifier: input.verifier,
          }),
        ),
      )
      .pipe(Effect.mapError(() => new Error("Poe token exchange request failed")))
    if (response.status < 200 || response.status >= 300) {
      const error = Option.getOrUndefined(decodeError(yield* response.text.pipe(Effect.orElseSucceed(() => ""))))
      const detail = error?.error_description || error?.error
      return yield* Effect.fail(
        new Error(
          detail && ![input.code, input.verifier].some((secret) => detail.includes(secret))
            ? `Poe token exchange failed: ${detail}`
            : `Poe token exchange failed (${response.status})`,
        ),
      )
    }
    const token = yield* HttpClientResponse.schemaBodyJson(Token)(response).pipe(
      Effect.mapError(() => new Error("Invalid Poe token response")),
    )
    const expires =
      token.api_key_expires_in == null ? maxExpiry : (yield* Clock.currentTimeMillis) + token.api_key_expires_in * 1000
    if (!Number.isSafeInteger(expires) || expires > maxExpiry)
      return yield* Effect.fail(new Error("Invalid Poe API key expiry"))
    return Credential.OAuth.make({ type: "oauth", methodID, access: token.api_key, refresh: "", expires })
  })
}
