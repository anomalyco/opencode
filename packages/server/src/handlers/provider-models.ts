import { Provider } from "@opencode/core/provider"
import { ProviderModels } from "@opencode/core/provider-models"
import {
  ProviderModelsRequestError,
  ProviderModelsUnsupportedError,
  ProviderNotFoundError,
} from "@opencode/protocol/errors"
import { Effect } from "effect"
import { response } from "../location"

/**
 * `provider.models` in the `server.experimental` group. Asks the provider's own API for its models. The providers and
 * the model list live at the request's Location, so they are acquired inside each handler rather than when the
 * process-global group is built.
 */
export const makeProviderModels = Effect.succeed({
  list: (providerID: Provider.ID) =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* ProviderModels.Service

      if (!(yield* providers.get(providerID)))
        return yield* new ProviderNotFoundError({
          providerID,
          message: `Provider not found: ${providerID}`,
        })
      return yield* response(models.list(providerID))
    }).pipe(
      Effect.catchTags({
        "ProviderModels.UnsupportedError": (error) =>
          Effect.fail(
            new ProviderModelsUnsupportedError({
              providerID: error.providerID,
              package: error.package,
              message: error.message,
            }),
          ),
        "ProviderModels.RequestError": (error) =>
          Effect.fail(
            new ProviderModelsRequestError({
              providerID: error.providerID,
              message: error.message,
              status: error.status,
            }),
          ),
      }),
    ),
})
