import type { IntegrationOAuthMethodRegistration } from "@opencode/plugin/effect/integration"
import { define } from "@opencode/plugin/effect/plugin"
import { Clock, Deferred, Effect, Exit, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Credential } from "../../credential.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { OauthCallbackPage } from "../../oauth/page.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import type { PluginInternal } from "../internal.js"
import { activeCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("digitalocean")
const integrationID = Integration.ID.make("digitalocean")
const methodID = Integration.MethodID.make("browser")

const clientID = "b1a6c5158156caac821fd1b30253ca8acb52454a48fa744420e41889cb589f82"
const authorizeEndpoint = "https://cloud.digitalocean.com/v1/oauth/authorize"
const revokeEndpoint = "https://cloud.digitalocean.com/v1/oauth/revoke"
const routersEndpoint = "https://api.digitalocean.com/v2/gen-ai/models/routers"
const callbackPort = 1456
const callbackPath = "/auth/callback"
const tokenPath = "/auth/token"
const RoutersResponse = Schema.Struct({
  model_routers: Schema.Array(Schema.Struct({ name: Schema.NonEmptyString })),
})
type Routers = (typeof RoutersResponse.Type)["model_routers"]
const decodeCallback = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      access_token: Schema.optional(Schema.String),
      expires_in: Schema.optional(Schema.String),
      state: Schema.optional(Schema.String),
      error: Schema.optional(Schema.String),
      error_description: Schema.optional(Schema.String),
    }),
  ),
)

const oauth = {
  integrationID,
  method: {
    id: methodID,
    type: "oauth",
    label: "Login with DigitalOcean",
  },
  authorize: () =>
    Effect.gen(function* () {
      const state = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url")
      const token = yield* Deferred.make<{ access: string; expiresIn: number }, Error>()
      const { port } = yield* OauthLoopback.listenLoopback({
        port: callbackPort,
        host: "localhost",
        inUse: (port) =>
          `DigitalOcean login needs local port ${port}, but it is already in use. Stop the process using that port and try again.`,
        handler: (request, response) => {
          const url = new URL(request.url ?? "/", "http://localhost")
          if (request.method === "GET" && url.pathname === callbackPath) {
            response
              .writeHead(200, { "Content-Type": "text/html" })
              .end(OauthCallbackPage.bootstrap({ tokenPath, provider: "DigitalOcean" }))
            return
          }
          if (request.method === "POST" && url.pathname === tokenPath) {
            const chunks: Buffer[] = []
            request.on("data", (chunk: Buffer) => chunks.push(chunk))
            request.on("end", () => {
              const body = Option.getOrUndefined(decodeCallback(Buffer.concat(chunks).toString("utf8")))
              const error = body?.error_description || body?.error
              const access = body?.access_token
              if (error || !access || body?.state !== state) {
                const message = error || (access ? "Invalid OAuth state" : "Missing access token")
                Deferred.doneUnsafe(token, Exit.fail(new Error(message)))
                response.writeHead(400, { "Content-Type": "application/json" }).end(JSON.stringify({ error: message }))
                return
              }
              const expires = Number.parseInt(body.expires_in ?? "0", 10)
              Deferred.doneUnsafe(
                token,
                Exit.succeed({
                  access,
                  expiresIn: Number.isFinite(expires) && expires > 0 ? expires : 60 * 60 * 24 * 30,
                }),
              )
              response.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({ ok: true }))
            })
            return
          }
          response.writeHead(404).end("Not found")
        },
      })
      const redirect = `http://localhost:${port}${callbackPath}`
      return {
        mode: "auto" as const,
        url: `${authorizeEndpoint}?${new URLSearchParams({
          response_type: "token",
          client_id: clientID,
          redirect_uri: redirect,
          scope: "genai:read inference:query",
          state,
        })}`,
        instructions: "Complete authorization in your browser. This window will close automatically.",
        callback: Effect.gen(function* () {
          const payload = yield* Deferred.await(token)
          return Credential.OAuth.make({
            type: "oauth",
            methodID,
            access: payload.access,
            refresh: "",
            expires: (yield* Clock.currentTimeMillis) + payload.expiresIn * 1000,
          })
        }),
      }
    }),
} satisfies IntegrationOAuthMethodRegistration

export const DigitalOceanPlugin = define({
  id: "opencode.provider.digitalocean",
  effect: Effect.fn(function* (ctx) {
    const cache = yield* SharedCache.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: { routers: [] } as { readonly key?: string; readonly routers: Routers },
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("DigitalOceanPlugin.load")(function* (current, options) {
        const { connection, credential } = yield* activeCredential(ctx, integrationID)
        if (!connection || credential?.type !== "oauth" || credential.methodID !== methodID)
          return { connection, value: { routers: [] }, poll: false }
        const key = `digitalocean:${IntegrationConnection.key(connection)}`
        // An expired token cannot be refreshed, so it keeps the routers already loaded for the connection.
        if (credential.expires !== 0 && credential.expires <= (yield* Clock.currentTimeMillis))
          return { connection, value: current.key === key ? current : { key, routers: [] }, poll: false }
        const routers = yield* cache
          .get({
            key,
            ...options,
            load: Effect.gen(function* () {
              const latest = yield* ctx.integration.connection.resolve(connection)
              if (latest?.type !== "oauth" || latest.methodID !== methodID)
                return yield* Effect.fail(new Error("DigitalOcean connection has no OAuth credential"))
              const response = yield* http
                .execute(
                  HttpClientRequest.get(routersEndpoint).pipe(
                    HttpClientRequest.bearerToken(latest.access),
                    HttpClientRequest.acceptJson,
                    HttpClientRequest.setHeader("User-Agent", App.useragent(ctx.app)),
                  ),
                )
                .pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(RoutersResponse)), Effect.timeout("10 seconds"))
              return response.model_routers.toSorted((a, b) => a.name.localeCompare(b.name))
            }),
          })
          .pipe(Effect.orElseSucceed((): Routers => []))
        return { connection, value: { key, routers } }
      }),
    })

    yield* ctx.integration.transform((draft) => {
      draft.method.update({
        ...oauth,
        // Implicit-flow sign-ins have no refresh token, so the access token is what gets revoked.
        revoke: (value) =>
          http
            .execute(
              HttpClientRequest.post(revokeEndpoint).pipe(
                HttpClientRequest.bearerToken(value.access),
                HttpClientRequest.bodyUrlParams({ token: value.access }),
              ),
            )
            .pipe(
              Effect.mapError((cause) => new Error("DigitalOcean revocation failed", { cause })),
              // Removal waits on this, so give up quickly; an unrevoked token just expires unused.
              Effect.timeout("5 seconds"),
            ),
      })
    })
    yield* ctx.provider.transform((evt) => {
      if (!evt.get(providerID)) return
      for (const router of discovered.current.routers) {
        const id = `router:${router.name}`
        if (evt.get(providerID)?.models.has(Model.ID.make(id))) continue
        evt.models.update(providerID, id, (draft) => {
          draft.name = router.name
          draft.family = Model.Family.make("digitalocean-inference-routers")
          draft.capabilities = { tools: true, input: ["text"], output: ["text"] }
          draft.limit = { context: 128_000, output: 8_192 }
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)
