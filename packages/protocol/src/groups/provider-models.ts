import { Location } from "@opencode/schema/location"
import { Provider } from "@opencode/schema/provider"
import { Context, Schema } from "effect"
import { HttpApiEndpoint, HttpApiMiddleware, OpenApi } from "effect/http-api"
import { ProviderModelsRequestError, ProviderModelsUnsupportedError, ProviderNotFoundError } from "../errors.js"
import { LocationQuery, locationQueryOpenApi } from "./location.js"

const EXPERIMENTAL = "Experimental: may change without compatibility guarantees."

/**
 * Lives in the `server.experimental` group (see `groups/experimental.ts`). The handler reads the provider catalog and
 * the provider settings at the request's Location, so these endpoints carry the location middleware like the provider
 * group does.
 */
export const makeProviderModelsEndpoints = <LocationId extends HttpApiMiddleware.AnyId, LocationService>(
  locationMiddleware: Context.Key<LocationId, LocationService>,
) =>
  [
    HttpApiEndpoint.get("provider.models", "/api/experimental/provider/:providerID/models", {
      params: { providerID: Provider.ID },
      query: LocationQuery,
      success: Location.response(Schema.Array(Provider.RemoteModel)),
      error: [ProviderNotFoundError, ProviderModelsUnsupportedError, ProviderModelsRequestError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.provider.models",
          summary: "List provider models",
          description: `Ask the provider's own API for the models it currently offers. These are the provider's live models, not the catalog or the config. ${EXPERIMENTAL}`,
          transform: (operation) => ({ ...operation, tags: ["experimental"] }),
        }),
      ),
  ] as const
