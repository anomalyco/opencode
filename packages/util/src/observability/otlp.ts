import { Layer, Tracer } from "effect"
import { FetchHttpClient } from "effect/http"
import { OtlpExporter, OtlpLogger, OtlpSerialization, OtlpTracer } from "effect/observability"
import { runID } from "./shared.js"

export interface Options {
  readonly endpoint?: string
  readonly headers?: string
}

export interface App {
  readonly client: string
  readonly version: string
  readonly channel: string
}

function parseHeaders(value?: string) {
  if (!value) return undefined
  return Object.fromEntries(
    value.split(",").flatMap((entry): [string, string][] => {
      const index = entry.indexOf("=")
      if (index < 0) return []
      const rawKey = entry.slice(0, index).trim()
      if (!rawKey) return []
      try {
        const key = decodeURIComponent(rawKey)
        const val = decodeURIComponent(entry.slice(index + 1).trim())
        // Require visible ASCII + HTAB (matching cli-rs); Headers strips edge CR/LF and allows CTLs.
        if (/[^\t\x20-\x7e]/.test(val)) return []
        new Headers([[key, val]])
        return [[key, val]]
      } catch {
        return []
      }
    }),
  )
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

export function resource(app: App = { client: "opencode", version: "unknown", channel: "local" }): {
  serviceName: string
  serviceVersion: string
  attributes: Record<string, string>
} {
  return {
    serviceName: "opencode",
    serviceVersion: app.version,
    attributes: {
      ...resourceAttributes(),
      "deployment.environment.name": app.channel,
      "opencode.client": app.client,
      "opencode.run": runID(),
      "service.instance.id": runID(),
    },
  }
}

export function loggers(options: Options | undefined, app: App) {
  const endpoint = options?.endpoint?.replace(/\/+$/, "")
  if (!endpoint) return []
  return [
    OtlpLogger.make({
      url: `${endpoint}/v1/logs`,
      resource: resource(app),
      headers: parseHeaders(options?.headers),
    }),
  ]
}

export function tracingLayer(options: Options | undefined, app: App) {
  const endpoint = options?.endpoint?.replace(/\/+$/, "")
  if (!endpoint) return Layer.empty
  return Layer.effect(
    Tracer.Tracer,
    OtlpTracer.make({
      url: `${endpoint}/v1/traces`,
      resource: resource(app),
      headers: parseHeaders(options?.headers),
    }),
  ).pipe(
    Layer.provide(OtlpSerialization.layerJson),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(OtlpExporter.layerFlusher),
  )
}

export * as Otlp from "./otlp.js"
