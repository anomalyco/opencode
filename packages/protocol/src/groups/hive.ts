import { Hive } from "@opencode/schema/hive"
import { Location } from "@opencode/schema/location"
import { Session } from "@opencode/schema/session"
import { Schema } from "effect"
import { HttpApiEndpoint, OpenApi } from "effect/http-api"
import { LocationNotFoundError } from "../errors.js"
import { LocationQuery, locationQueryOpenApi } from "./location.js"

const EXPERIMENTAL = "Experimental: may change without compatibility guarantees."

const annotations = (identifier: string, summary: string, description: string) =>
  OpenApi.annotations({
    identifier: `experimental.hive.${identifier}`,
    summary,
    description: `${description} ${EXPERIMENTAL}`,
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  })

export class HiveInvalidFileError extends Schema.TaggedError<HiveInvalidFileError>()(
  "HiveInvalidFileError",
  { path: Schema.String, message: Schema.String },
  { httpApiStatus: 400 },
) {}

export class HiveRerouteNotFoundError extends Schema.TaggedError<HiveRerouteNotFoundError>()(
  "HiveRerouteNotFoundError",
  { id: Schema.String, message: Schema.String },
  { httpApiStatus: 404 },
) {}

const Empty = Schema.Struct({})

const Assigned = Schema.Struct({ name: Schema.String, exists: Schema.Boolean })

const Directory = Schema.Struct({
  directory: Schema.String,
  parent: Schema.optional(Schema.String),
  entries: Schema.Array(
    Schema.Struct({
      name: Schema.String,
      path: Schema.String,
      type: Schema.Literals(["directory", "file"]),
    }),
  ),
})

const Pending = Schema.Struct({
  requests: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      sessionID: Session.ID,
      agentID: Schema.String,
      route: Hive.Route,
      error: Schema.String,
    }),
  ),
})

const Usage = Schema.Struct({
  agents: Schema.Array(
    Schema.Struct({
      agentID: Schema.String,
      sessionID: Session.ID,
      tokens: Schema.Number,
      cost: Schema.Number,
    }),
  ),
})

const FilesQuery = Schema.Struct({
  ...LocationQuery.fields,
  directory: Schema.optional(Schema.String),
})

const UsageQuery = Schema.Struct({
  ...LocationQuery.fields,
  sessionID: Session.ID,
})

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). Location-scoped like `flag`. */
export const HiveEndpoints = [
  HttpApiEndpoint.get("hive.status", "/api/experimental/hive", {
    query: LocationQuery,
    success: Location.response(Hive.Status),
    error: [LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("status", "Get Hive status", "Read the active swarm, swarms, stacks, harnesses and agent routes."),
    ),
  HttpApiEndpoint.post("hive.swarm", "/api/experimental/hive/swarm", {
    query: LocationQuery,
    payload: Schema.Struct({ name: Schema.optional(Hive.Name) }),
    success: Location.response(Empty),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("swarm", "Select swarm", "Activate a swarm by name, or deactivate the swarm when no name is given."),
    ),
  HttpApiEndpoint.post("hive.stack", "/api/experimental/hive/stack", {
    query: LocationQuery,
    payload: Schema.Struct({ name: Schema.String }),
    success: Location.response(Empty),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(annotations("stack", "Select stack", "Select a stack by name. Clears every pin.")),
  HttpApiEndpoint.post("hive.routeKind", "/api/experimental/hive/route-kind", {
    query: LocationQuery,
    payload: Schema.Struct({ stack: Schema.String, kind: Hive.RouteKind }),
    success: Location.response(Empty),
    error: [LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("routeKind", "Set route preference", "Choose API or ACP routes for models reachable both ways."),
    ),
  HttpApiEndpoint.post("hive.pin", "/api/experimental/hive/pin", {
    query: LocationQuery,
    payload: Schema.Struct({ agent: Schema.String, route: Hive.Route }),
    success: Location.response(Empty),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(annotations("pin", "Pin an agent's route", "Pin one agent of the active swarm to a route.")),
  HttpApiEndpoint.post("hive.swarmAdd", "/api/experimental/hive/swarm/add", {
    query: LocationQuery,
    payload: Schema.Struct({ path: Schema.String, replace: Schema.Boolean }),
    success: Location.response(Assigned),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(annotations("swarmAdd", "Add a swarm", "Add a swarm from a JSON file.")),
  HttpApiEndpoint.post("hive.stackAdd", "/api/experimental/hive/stack/add", {
    query: LocationQuery,
    payload: Schema.Struct({ path: Schema.String, replace: Schema.Boolean }),
    success: Location.response(Assigned),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(annotations("stackAdd", "Add a stack", "Add a custom stack from a JSON file.")),
  HttpApiEndpoint.post("hive.remove", "/api/experimental/hive/remove", {
    query: LocationQuery,
    payload: Schema.Struct({ kind: Schema.Literals(["swarm", "stack"]), name: Schema.String }),
    success: Location.response(Empty),
    error: [HiveInvalidFileError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations(
        "remove",
        "Remove a swarm or stack",
        "Remove a custom swarm or stack. Built-in and auto ones are refused.",
      ),
    ),
  HttpApiEndpoint.get("hive.files", "/api/experimental/hive/files", {
    query: FilesQuery,
    success: Location.response(Directory),
    error: [LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("files", "List files", "List directories and JSON files for choosing a swarm or stack file."),
    ),
  HttpApiEndpoint.post("hive.reroute", "/api/experimental/hive/reroute", {
    query: LocationQuery,
    payload: Schema.Struct({
      id: Schema.String,
      route: Schema.optional(Hive.Route),
      scope: Schema.Literals(["agent", "provider"]),
    }),
    success: Location.response(Empty),
    error: [HiveRerouteNotFoundError, LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("reroute", "Answer a reroute request", "Pick another route for a parked dispatch, or cancel it."),
    ),
  HttpApiEndpoint.get("hive.pending", "/api/experimental/hive/pending", {
    query: LocationQuery,
    success: Location.response(Pending),
    error: [LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(annotations("pending", "List reroute requests", "List dispatches waiting for a route choice.")),
  HttpApiEndpoint.get("hive.usage", "/api/experimental/hive/usage", {
    query: UsageQuery,
    success: Location.response(Usage),
    error: [LocationNotFoundError],
  })
    .annotateMerge(locationQueryOpenApi)
    .annotateMerge(
      annotations("usage", "Get Hive usage", "Sum tokens and cost of the Hive agents that ran under a session."),
    ),
] as const
