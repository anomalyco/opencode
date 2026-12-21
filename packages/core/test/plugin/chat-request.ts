import { AI, ai, type LanguageModel } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { Effect, Exit, Layer } from "effect"
import { HttpClient, HttpClientRequest } from "effect/http"

// `{identity:corp}` in a header a gateway route reads instead of Authorization, and in Authorization with another
// scheme. Either way chat sends that header and no bearer token of its own.
export const identityHeaders = (
  token: string,
): { configured: Record<string, string>; sent: Record<string, string> }[] => [
  { configured: { "X-Corp-Token": "{identity:corp}" }, sent: { "x-corp-token": token } },
  { configured: { Authorization: "Token {identity:corp}" }, sent: { authorization: `Token ${token}` } },
]

/** The headers among `names` that `headers` has. */
export const pick = (headers: Headers | undefined, names: readonly string[]) =>
  Object.fromEntries(names.flatMap((name) => (headers?.has(name) ? [[name, headers.get(name)]] : [])))

/** What a chat request with this model sends once the session's `http.request` hooks have run, captured unsent. */
export const chatRequest = Effect.fn(function* (providerID: Provider.ID, modelID: string) {
  const models = yield* Model.Service
  const info = yield* models.get(providerID, Model.ID.make(modelID))
  if (!info) return yield* Effect.die(`no model ${providerID}/${modelID}`)
  const resolver = yield* ModelResolver.Service
  const request = yield* sent((yield* resolver.resolveModel(info)).model)
  const hooks = yield* PluginHooks.Service
  const event = yield* hooks.trigger("session", "http.request", {
    sessionID: Session.ID.make("ses_chat"),
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID, id: info.id }),
    kind: "primary",
    request: new Request(request.url, { method: "POST", headers: request.headers, body: "{}" }),
  })
  return event.request
}, Effect.provide(ModelResolver.layer))

export const chatHeaders = (providerID: Provider.ID, modelID: string) =>
  chatRequest(providerID, modelID).pipe(Effect.map((request) => request.headers))

const sent = Effect.fnUntraced(function* (model: LanguageModel) {
  const requests: Array<HttpClientRequest.HttpClientRequest> = []
  const http = Layer.succeed(
    HttpClient.HttpClient,
    HttpClient.make((request) =>
      Effect.sync(() => requests.push(request)).pipe(Effect.andThen(Effect.die("captured"))),
    ),
  )
  const exit = yield* ai
    .generate({ model, prompt: "Hello" })
    .pipe(Effect.provide(Layer.fresh(AI.layer).pipe(Layer.provide(http))), Effect.exit)
  const request = requests[0]
  if (request !== undefined) return request
  return yield* Exit.isFailure(exit) ? Effect.failCause(exit.cause) : Effect.die("no request was sent")
})
