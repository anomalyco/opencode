import { AI } from "@opencode/ai/effect"
import { Context, Effect, Layer, Option } from "effect"
import { FetchHttpClient, HttpClient, HttpClientError, HttpClientRequest } from "effect/http"
import { Socket } from "effect/socket"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { ClientTls } from "#client-tls"
import { App } from "../app.js"
import { WebSocketConstructor } from "./websocket-constructor.js"

// Bun's fetch ends a request after five quiet minutes, before provider routes' own header and chunk timeouts.
const withoutBunTimeout = Layer.effect(
  HttpClient.HttpClient,
  Effect.gen(function* () {
    const client = yield* HttpClient.HttpClient
    return HttpClient.transformResponse(
      client,
      Effect.provideService(FetchHttpClient.RequestInit, { timeout: false } as BunFetchRequestInit),
    )
  }),
)

// Presents the model's client certificate (provider `settings.tls`) on its HTTPS requests, through this runtime's
// certificate-capable fetch. The TLS handshake only sends it to servers that request one.
const withClientCertificate = Layer.effect(
  HttpClient.HttpClient,
  Effect.gen(function* () {
    const client = yield* HttpClient.HttpClient
    return HttpClient.transform(client, (effect, request) =>
      Effect.gen(function* () {
        const tls = yield* AI.CurrentTls
        if (!tls || !request.url.startsWith("https:")) return yield* effect
        const sender = ClientTls.sender(tls)
        if (!sender)
          return yield* new HttpClientError.HttpClientError({
            reason: new HttpClientError.TransportError({
              request,
              description: "Client certificates aren't supported on this runtime",
            }),
          })
        const init: RequestInit = Option.getOrElse(yield* Effect.serviceOption(FetchHttpClient.RequestInit), () => ({}))
        return yield* HttpClient.execute(request).pipe(
          Effect.provide(FetchHttpClient.layer),
          Effect.provideService(FetchHttpClient.Fetch, sender.fetch),
          Effect.provideService(FetchHttpClient.RequestInit, {
            ...init,
            ...sender.init,
            // A followed redirect keeps the TLS options, so it would present the certificate to whatever host the
            // server names.
            redirect: init.redirect === "manual" ? "manual" : "error",
          }),
        )
      }),
    )
  }),
)

/** The HTTP client behind `AI`: model requests, media downloads and Realtime. */
export class AIHttpClient extends Context.Service<AIHttpClient, HttpClient.HttpClient>()("@opencode/AIHttpClient") {}

// Sends a provider's requests through its HTTP(S) proxy (provider `settings.proxy`), which replaces the environment's
// proxy variables for that provider, so one provider can use its own route while the rest connect as before. Only the
// runtime's fetch can route through a proxy.
export const withProxy = Layer.effect(
  HttpClient.HttpClient,
  Effect.gen(function* () {
    const client = yield* HttpClient.HttpClient
    return HttpClient.transform(client, (effect, request) =>
      Effect.gen(function* () {
        const proxy = yield* AI.CurrentProxy
        if (!proxy) return yield* effect
        const fetch = yield* FetchHttpClient.Fetch
        const init: RequestInit = Option.getOrElse(yield* Effect.serviceOption(FetchHttpClient.RequestInit), () => ({}))
        return yield* HttpClient.execute(request).pipe(
          Effect.provide(FetchHttpClient.layer),
          Effect.provideService(
            FetchHttpClient.Fetch,
            // The environment's NO_PROXY bypasses even an explicit init.proxy (as curl's --noproxy beats --proxy), so
            // the provider's proxy suspends it for the call. Bun reads the variable synchronously, and the suspend and
            // restore are one synchronous window, so no other request can run inside it.
            (input: Parameters<typeof fetch>[0], init?: RequestInit) => {
              const upper = process.env.NO_PROXY
              const lower = process.env.no_proxy
              if (upper !== undefined) delete process.env.NO_PROXY
              if (lower !== undefined) delete process.env.no_proxy
              const sent = fetch(input, { ...init, proxy })
              if (upper !== undefined) process.env.NO_PROXY = upper
              if (lower !== undefined) process.env.no_proxy = lower
              return sent
            },
          ),
          // The provider's own timeouts guard the request; Bun's fetch timeout would end a long response first.
          Effect.provideService(FetchHttpClient.RequestInit, { ...init, timeout: false } as BunFetchRequestInit),
        )
      }),
    )
  }),
)

export const aiHttpClient = makeGlobalNode({
  service: AIHttpClient,
  layer: Layer.effect(
    AIHttpClient,
    Effect.gen(function* () {
      const userAgent = App.useragent(yield* App.Service)
      // Chat requests and provider plugins that set their own User-Agent keep it.
      return HttpClient.mapRequest(yield* HttpClient.HttpClient, (request) =>
        request.headers["user-agent"] ? request : HttpClientRequest.setHeader(request, "User-Agent", userAgent),
      )
    }),
  ).pipe(Layer.provide(withoutBunTimeout), Layer.provide(withClientCertificate), Layer.provide(withProxy)),
  deps: [App.node, httpClient],
})

export const aiClient = makeGlobalNode({
  service: AI.Service,
  layer: AI.layer.pipe(Layer.provide(Layer.effect(HttpClient.HttpClient, Effect.service(AIHttpClient)))),
  deps: [aiHttpClient],
})

export const webSocketConstructor = makeGlobalNode({
  service: Socket.WebSocketConstructor,
  layer: WebSocketConstructor.layer,
  deps: [],
})

export * as LayerNodePlatform from "./app-node-platform.js"
