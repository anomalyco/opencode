import { Shell } from "@opencode/schema/shell"
import { Location } from "@opencode/schema/location"
import { Context, Schema } from "effect"
import { HttpApiEndpoint, HttpApiMiddleware, HttpApiSchema, OpenApi } from "effect/http-api"
import { InvalidRequestError, ServiceUnavailableError } from "../../errors.js"
import { LocationQuery, locationQueryOpenApi } from "../location.js"

const root = "/api/experimental/web-server"

const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.webServer.${identifier}`,
    summary,
    description: `${description} Experimental: may change without compatibility guarantees.`,
  })

export const makeWebServerEndpoints = <LocationId extends HttpApiMiddleware.AnyId, LocationService>(
  locationMiddleware: Context.Key<LocationId, LocationService>,
) =>
  [
    HttpApiEndpoint.get("webServer.detect", `${root}/detect`, {
      query: LocationQuery,
      success: Location.response(
        Schema.NullOr(
          Schema.Struct({
            directory: Schema.String,
            script: Schema.String,
            command: Schema.String,
          }),
        ),
      ),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(annotations("detect", "Detect project server", "Find the project's dev, start, or serve script.")),
    HttpApiEndpoint.get("webServer.list", root, {
      query: LocationQuery,
      success: Location.response(Schema.Array(Shell.Info)),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(annotations("list", "List project servers", "List web servers running for this project.")),
    HttpApiEndpoint.post("webServer.start", `${root}/start`, {
      query: LocationQuery,
      payload: Schema.Struct({ script: Schema.String }),
      success: Location.response(Shell.Info),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(annotations("start", "Start project server", "Start the detected project web server script.")),
    HttpApiEndpoint.get("webServer.output", `${root}/:id/output`, {
      params: { id: Shell.ID },
      query: Schema.Struct({ ...LocationQuery.fields, ...Shell.OutputInput.fields }),
      success: Location.response(Shell.Output),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        annotations("output", "Read project server output", "Read captured output from a project server."),
      ),
    HttpApiEndpoint.delete("webServer.stop", `${root}/:id`, {
      params: { id: Shell.ID },
      query: LocationQuery,
      success: HttpApiSchema.NoContent,
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(annotations("stop", "Stop project server", "Stop a project web server.")),
    HttpApiEndpoint.post("webServer.clone", `${root}/clone`, {
      query: LocationQuery,
      payload: Schema.Struct({ remote: Schema.String, directory: Schema.String }),
      success: Schema.Struct({ directory: Schema.String }),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        annotations("clone", "Clone GitHub project", "Clone a GitHub repository into the chosen directory."),
      ),
    HttpApiEndpoint.post("webServer.unzip", `${root}/unzip`, {
      query: Schema.Struct({ ...LocationQuery.fields, directory: Schema.String }),
      payload: Schema.Uint8Array.pipe(HttpApiSchema.asUint8Array()),
      success: Schema.Struct({ directory: Schema.String }),
      error: [InvalidRequestError, ServiceUnavailableError],
    })
      .middleware(locationMiddleware)
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(annotations("unzip", "Import ZIP project", "Extract a ZIP project into the chosen directory.")),
  ] as const
