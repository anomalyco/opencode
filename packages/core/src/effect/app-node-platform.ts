import { AI } from "@opencode/ai/effect"
import { Context, Effect, Layer, Option } from "effect"
import { FetchHttpClient, HttpClient, HttpClientError, HttpClientRequest } from "effect/http"
import { Socket } from "effect/socket"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient, httpFetch } from "@opencode/util/effect/app-node-platform"
import { ClientTls } from "#client-tls"
import { HttpProxy } from "#http-proxy"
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

// Routes Node.js requests through undici's EnvHttpProxyAgent when proxy env vars are set, while leaving custom
// fetch functions and explicit caller dispatchers untouched.
const withEnvProxy = Layer.effect(
  HttpClient.HttpClient,
  Effect.gen(function* () {
    const client = yield* HttpClient.HttpClient
    const layerFetch = Option.getOrElse(yield* Effect.serviceOption(FetchHttpClient.Fetch), () => globalThis.fetch)
    return HttpClient.transform(client, (effect, request) =>
      Effect.gen(function* () {
        const requestFetch = Option.getOrElse(yield* Effect.serviceOption(FetchHttpClient.Fetch), () => layerFetch)
        if (requestFetch !== globalThis.fetch) return yield* effect
        const init: RequestInit & { readonly dispatcher?: unknown } = Option.getOrElse(
          yield* Effect.serviceOption(FetchHttpClient.RequestInit),
          () => ({}),
        )
        if (init.dispatcher !== undefined) return yield* effect
        const sender = HttpProxy.sender()
        if (!sender) return yield* effect
        return yield* HttpClient.execute(request).pipe(
          Effect.provide(FetchHttpClient.layer),
          Effect.provideService(FetchHttpClient.Fetch, sender.fetch),
          Effect.provideService(FetchHttpClient.RequestInit, {
            ...init,
            ...sender.init,
          }),
        )
      }),
    )
  }),
)

/** The HTTP client behind `AI`: model requests, media downloads and Realtime. */
export class AIHttpClient extends Context.Service<AIHttpClient, HttpClient.HttpClient>()("@opencode/AIHttpClient") {}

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
  ).pipe(Layer.provide(withoutBunTimeout), Layer.provide(withClientCertificate), Layer.provide(withEnvProxy)),
  deps: [App.node, httpClient, httpFetch],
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
