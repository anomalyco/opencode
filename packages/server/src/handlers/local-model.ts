import { LocalModel } from "@opencode/core/local-model"
import { InvalidRequestError, ServiceUnavailableError } from "@opencode/protocol/errors"
import type { Provider } from "@opencode/schema/provider"
import { Effect } from "effect"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { response } from "../location"

export const LocalModelHandler = HttpApiBuilder.group(Api, "server.localModel", (handlers) =>
  Effect.gen(function* () {
    return handlers
      .handle(
        "localModel.runtimes",
        Effect.fn("server.localModel.runtimes")(function* () {
          const runtimes = yield* LocalModel.Service
          return yield* response(runtimes.list())
        }),
      )
      .handle(
        "localModel.search",
        Effect.fn("server.localModel.search")(function* (request) {
          const runtime = yield* requireSearch(request.query.providerID)
          return yield* response(
            runtime.query(request.query.query?.trim() ?? "").pipe(Effect.mapError(unavailable(request.query))),
          )
        }),
      )
      .handle(
        "localModel.variants",
        Effect.fn("server.localModel.variants")(function* (request) {
          const runtime = yield* requireSearch(request.query.providerID)
          return yield* response(runtime.variants(request.query.name).pipe(Effect.mapError(unavailable(request.query))))
        }),
      )
      .handle(
        "localModel.pull",
        Effect.fn("server.localModel.pull")(function* (request) {
          const runtime = yield* requireRuntime(request.payload.providerID)
          return runtime.pull(request.payload.model)
        }),
      )
  }),
)

const requireRuntime = Effect.fnUntraced(function* (providerID: Provider.ID) {
  const runtimes = yield* LocalModel.Service
  const runtime = yield* runtimes.get(providerID)
  if (runtime) return runtime
  return yield* new InvalidRequestError({
    message: `No local model runtime: ${providerID}`,
    kind: "local_model_runtime_not_found",
    field: "providerID",
  })
})

const requireSearch = Effect.fnUntraced(function* (providerID: Provider.ID) {
  const runtime = yield* requireRuntime(providerID)
  if (runtime.search) return runtime.search
  return yield* new InvalidRequestError({
    message: `${runtime.name} cannot search for models`,
    kind: "local_model_search_unsupported",
    field: "providerID",
  })
})

function unavailable(input: { readonly providerID: Provider.ID }) {
  return (error: LocalModel.RequestError) =>
    new ServiceUnavailableError({ message: error.message, service: input.providerID })
}
