import { Location } from "@opencode/schema/location"
import { LocalModel } from "@opencode/schema/local-model"
import { Provider } from "@opencode/schema/provider"
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiGroup, HttpApiSchema, OpenApi } from "effect/http-api"
import { InvalidRequestError, ServiceUnavailableError } from "../errors.js"
import { LocationQuery, locationQueryOpenApi } from "./location.js"

const errors = [InvalidRequestError, ServiceUnavailableError] as const
const experimental = "Experimental: may change without compatibility guarantees."

export const LocalModelGroup = HttpApiGroup.make("server.localModel")
  .add(
    HttpApiEndpoint.get("localModel.runtimes", "/api/experimental/local-model/runtime", {
      query: LocationQuery,
      success: Location.response(Schema.Array(LocalModel.Runtime)),
    })
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.localModel.runtimes",
          summary: "List local model runtimes",
          description: `Return the local runtimes that can pull models. ${experimental}`,
        }),
      ),
  )
  .add(
    HttpApiEndpoint.get("localModel.search", "/api/experimental/local-model/search", {
      query: Schema.Struct({
        ...LocationQuery.fields,
        providerID: Provider.ID,
        query: Schema.optional(Schema.String).annotate({ description: "Omit to list popular repositories." }),
      }),
      success: Location.response(Schema.Array(LocalModel.Result)),
      error: errors,
    })
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.localModel.search",
          summary: "Search model registries",
          description: `Search the model registries of a local runtime, with each result's download size and memory fit. ${experimental}`,
        }),
      ),
  )
  .add(
    HttpApiEndpoint.get("localModel.variants", "/api/experimental/local-model/variant", {
      query: Schema.Struct({ ...LocationQuery.fields, providerID: Provider.ID, name: Schema.NonEmptyString }),
      success: Location.response(Schema.Array(LocalModel.Variant)),
      error: errors,
    })
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.localModel.variants",
          summary: "List model variants",
          description: `List the pullable tags of a search result. ${experimental}`,
        }),
      ),
  )
  .add(
    HttpApiEndpoint.post("localModel.pull", "/api/experimental/local-model/pull", {
      query: LocationQuery,
      payload: Schema.Struct({ providerID: Provider.ID, model: Schema.NonEmptyString }),
      success: HttpApiSchema.StreamSse({ data: LocalModel.PullEvent }),
      error: InvalidRequestError,
    })
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.localModel.pull",
          summary: "Pull a model",
          description: `Pull a model into a local runtime and stream its progress, ending with success or error. Closing the stream stops the download or only the reporting, per the runtime's \`cancel\`. ${experimental}`,
        }),
      ),
  )
  .annotateMerge(
    OpenApi.annotations({
      title: "localModel",
      description: "Experimental local model runtime routes.",
    }),
  )
