export * as ConfigTelemetry from "./telemetry.js"

import { Schema } from "effect"
import { optional } from "../schema.js"

export class Otlp extends Schema.Class<Otlp>("Config.Telemetry.Otlp")({
  endpoint: Schema.String.pipe(optional).annotate({
    description: "OTLP/HTTP base URL. Logs go to /v1/logs and traces to /v1/traces.",
  }),
  headers: Schema.Record(Schema.String, Schema.String).pipe(optional).annotate({
    description: "Headers sent with every OTLP request",
  }),
  resource_attributes: Schema.Record(Schema.String, Schema.String).pipe(optional).annotate({
    description: "Resource attributes added to exported logs and traces",
  }),
}) {}

export class Info extends Schema.Class<Info>("Config.Telemetry")({
  otlp: Otlp.pipe(optional),
}) {}
