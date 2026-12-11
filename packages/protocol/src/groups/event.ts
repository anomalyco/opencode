import { Space } from "@opencode/schema/space"
import { Session } from "@opencode/schema/session"
import { Event } from "@opencode/schema/event"
import { EventManifest } from "@opencode/schema/event-manifest"
import { Location } from "@opencode/schema/location"
import type { Definition } from "@opencode/schema/event"
import { Schema } from "effect"
import { EventStreamNotFoundError } from "../errors.js"
import { HttpApiEndpoint, HttpApiGroup, HttpApiSchema, OpenApi } from "effect/http-api"

const fields = {
  id: Event.ID,
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  location: Schema.optional(Location.PublicRef),
}

const rpcEvent = Schema.Struct({
  id: Event.ID,
  created: Schema.Finite,
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  type: Schema.TemplateLiteral(["rpc.", Schema.String]),
  location: Location.PublicRef,
  data: Schema.Record(Schema.String, Schema.Unknown),
}).annotate({ identifier: "V2Event.rpc" })

const schema = <const Definitions extends ReadonlyArray<Definition>>(definitions: Definitions) =>
  Schema.Union([
    ...definitions,
    // Sent only by the event feed to streams subscribed to their space, never on the bus, so plugins do not see them.
    ...Space.Event.Definitions,
    rpcEvent,
    ...(definitions.some((definition) => definition.type === "server.connected")
      ? []
      : [
          Schema.Struct({
            ...fields,
            type: Schema.Literal("server.connected"),
            data: Schema.Struct({
              // Optional for clients and fixtures that predate it; the server always sends it.
              stream: Schema.optional(Schema.String).annotate({
                description: "This stream's random ID, which addresses it, e.g. in experimental.space.subscribe.",
              }),
            }),
          }).annotate({ identifier: "V2Event.server.connected" }),
        ]),
  ]).annotate({ identifier: "V2Event" })

const query = <const Definitions extends ReadonlyArray<Definition>>(definitions: Definitions) =>
  Schema.Struct({
    focusSessionIDs: Schema.optional(Schema.String.check(Schema.isPattern(/^(?:ses_[^,]*(?:,ses_[^,]*)*)?$/))).annotate(
      {
        description:
          "Comma-separated session IDs whose content events to receive. An empty string enables focus with no sessions; omission leaves the stream unfiltered. Lifecycle and attention events remain global, subject to types.",
      },
    ),
    types: Schema.optional(
      Schema.ArrayEnsure(
        Schema.Union([
          Schema.Literals(
            definitions.map((definition) => definition.type) as ReadonlyArray<Definitions[number]["type"]>,
          ),
          rpcEvent.fields.type,
        ]),
      ),
    ).annotate({
      description:
        "Only send events of these types, plus the initial server.connected event. When omitted, all events are sent.",
    }),
  }).annotate({ identifier: "EventSubscribeQuery" })

const make = <const Definitions extends ReadonlyArray<Definition>>(definitions: Definitions) => {
  const EventSchema = schema(definitions)
  const Query = query(definitions)
  return {
    schema: EventSchema,
    query: Query,
    group: HttpApiGroup.make("server.event")
      .add(
        HttpApiEndpoint.get("event.subscribe", "/api/event", {
          query: Query,
          success: HttpApiSchema.StreamSse({ data: EventSchema }),
        }).annotateMerge(
          OpenApi.annotations({
            identifier: "event.subscribe",
            summary: "Subscribe to events",
            description:
              "Subscribe to native events and plugin RPC events across all server locations. Volatile by contract: a slow consumer overflows and fails the stream, and events during disconnection are missed.",
          }),
        ),
      )
      .add(
        HttpApiEndpoint.put("event.focus", "/api/event/:stream/focus", {
          params: { stream: Schema.String },
          payload: Schema.Struct({ sessionIDs: Schema.NullOr(Schema.Array(Session.ID)) }),
          success: HttpApiSchema.NoContent,
          error: EventStreamNotFoundError,
        }).annotateMerge(
          OpenApi.annotations({
            identifier: "event.focus",
            summary: "Set event stream focus",
            description:
              "Replace the focused sessions for a live stream without reconnecting. An empty array receives only global events; null restores unfiltered delivery. Already queued frames are unchanged. Use the stream ID from server.connected.",
          }),
        ),
      )
      .annotateMerge(OpenApi.annotations({ title: "event", description: "Experimental event stream routes." })),
  }
}

export const makeEventGroup = <const Definitions extends ReadonlyArray<Definition>>(definitions: Definitions) =>
  make(definitions).group

const event = make(EventManifest.ServerDefinitions)
export const EventSubscribeQuery = event.query
export const EventGroup = event.group
export const OpenCodeEvent = event.schema
export type OpenCodeEvent = typeof OpenCodeEvent.Type
export type OpenCodeEventEncoded = typeof OpenCodeEvent.Encoded
export const isOpenCodeEvent = (event: { readonly type: string }): event is OpenCodeEvent =>
  event.type === "server.connected" || EventManifest.isServer(event) || event.type.startsWith("rpc.")
