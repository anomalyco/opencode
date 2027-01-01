import { Layer, Tracer } from "effect"
import { FetchHttpClient } from "effect/http"
import { OtlpExporter, OtlpLogger, OtlpSerialization, OtlpTracer } from "effect/observability"
import { runID } from "./shared.js"

export interface Options {
  readonly endpoint?: string
  /** `OTEL_EXPORTER_OTLP_HEADERS` text, or already-split headers from managed config. */
  readonly headers?: string | Readonly<Record<string, string>>
  /** Resource attributes that override `OTEL_RESOURCE_ATTRIBUTES` entries with the same key. */
  readonly attributes?: Readonly<Record<string, string>>
}

export interface App {
  readonly client: string
  readonly version: string
  readonly channel: string
}

function parseHeaders(value?: Options["headers"]) {
  if (typeof value === "object") return { ...value }
  return value
    ? value.split(",").reduce(
        (acc, entry) => {
          const [key, ...value] = entry.split("=")
          acc[key] = value.join("=")
          return acc
        },
        {} as Record<string, string>,
      )
    : undefined
}

function resourceAttributes() {
  const value = process.env.OTEL_RESOURCE_ATTRIBUTES
  if (!value) return {}
  try {
    return Object.fromEntries(
      value.split(",").map((entry) => {
        const index = entry.indexOf("=")
        if (index < 1) throw new Error("Invalid OTEL_RESOURCE_ATTRIBUTES entry")
        return [decodeURIComponent(entry.slice(0, index)), decodeURIComponent(entry.slice(index + 1))]
      }),
    )
  } catch {
    return {}
  }
}

export function resource(
  app: App = { client: "opencode", version: "unknown", channel: "local" },
  attributes?: Options["attributes"],
): {
  serviceName: string
  serviceVersion: string
  attributes: Record<string, string>
} {
  return {
    serviceName: "opencode",
    serviceVersion: app.version,
    attributes: {
      ...resourceAttributes(),
      ...attributes,
      "deployment.environment.name": app.channel,
      "opencode.client": app.client,
      "opencode.run": runID(),
      "service.instance.id": runID(),
    },
  }
}

export function loggers(options: Options | undefined, app: App) {
  if (!options?.endpoint) return []
  return [
    OtlpLogger.make({
      url: `${options.endpoint}/v1/logs`,
      resource: resource(app, options.attributes),
      headers: parseHeaders(options.headers),
    }),
  ]
}

export function tracingLayer(options: Options | undefined, app: App) {
  if (!options?.endpoint) return Layer.empty
  return Layer.effect(
    Tracer.Tracer,
    OtlpTracer.make({
      url: `${options.endpoint}/v1/traces`,
      resource: resource(app, options.attributes),
      headers: parseHeaders(options.headers),
    }),
  ).pipe(
    Layer.provide(OtlpSerialization.layerJson),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(OtlpExporter.layerFlusher),
  )
}

export * as Otlp from "./otlp.js"
