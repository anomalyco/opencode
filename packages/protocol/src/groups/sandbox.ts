import { Location } from "@opencode/schema/location"
import { Sandbox } from "@opencode/schema/sandbox"
import { HttpApiEndpoint, HttpApiGroup, OpenApi } from "effect/http-api"
import { LocationQuery, locationQueryOpenApi } from "./location.js"

export const SandboxGroup = HttpApiGroup.make("server.sandbox")
  .add(
    HttpApiEndpoint.get("sandbox.get", "/api/experimental/sandbox", {
      query: LocationQuery,
      success: Location.response(Sandbox.Status),
    })
      .annotateMerge(locationQueryOpenApi)
      .annotateMerge(
        OpenApi.annotations({
          identifier: "experimental.sandbox.get",
          summary: "Get sandbox status",
          description:
            "Experimental: may change without compatibility guarantees. Return whether shell commands at the location run in a sandbox, the config file that decides it, the effective policy, and the problems that fail sandboxed commands before launch.",
        }),
      ),
  )
  .annotateMerge(
    OpenApi.annotations({
      title: "sandbox",
      description: "Experimental sandbox routes.",
    }),
  )
