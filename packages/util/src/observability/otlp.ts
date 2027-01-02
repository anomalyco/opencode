import { Effect, Layer, Tracer } from "effect"
import { FetchHttpClient } from "effect/http"
import { OtlpExporter, OtlpLogger, OtlpSerialization, OtlpTracer } from "effect/observability"
import { runID } from "./shared.js"

type Signal = "TRACES" | "LOGS"

function env(name: string) {
  return process.env[name]?.trim() || undefined
}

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

function signalConfig(signal: Signal, suffix: string, options: Options | undefined) {
  if (env("OTEL_SDK_DISABLED")?.toLowerCase() === "true") return undefined
  const exporter = env(`OTEL_${signal}_EXPORTER`)
  if (exporter && !exporter.split(",").some((entry) => entry.trim().toLowerCase() === "otlp")) return undefined

  const protocol = (env(`OTEL_EXPORTER_OTLP_${signal}_PROTOCOL`) ?? env("OTEL_EXPORTER_OTLP_PROTOCOL"))?.toLowerCase()
  const serialization =
    !protocol || protocol === "http/protobuf"
      ? OtlpSerialization.layerProtobuf
      : protocol === "http/json"
        ? OtlpSerialization.layerJson
        : undefined
  // Skip unsupported protocols (such as grpc) instead of crashing or posting HTTP payloads to a non-HTTP endpoint.
  if (!serialization) return undefined

  const base = options?.endpoint?.trim().replace(/\/+$/, "")
  // Per the OTel spec, per-signal endpoints are exact URLs and must not have /v1/<signal> appended.
  const url = env(`OTEL_EXPORTER_OTLP_${signal}_ENDPOINT`) ?? (base ? `${base}${suffix}` : undefined)
  if (!url) return undefined

  const rawCompression = (
    env(`OTEL_EXPORTER_OTLP_${signal}_COMPRESSION`) ?? env("OTEL_EXPORTER_OTLP_COMPRESSION")
  )?.toLowerCase()
  const compression: "gzip" | "none" = rawCompression === "gzip" ? "gzip" : "none"

  const baseHeaders = parseHeaders(options?.headers)
  const signalHeaders = parseHeaders(env(`OTEL_EXPORTER_OTLP_${signal}_HEADERS`))
  const headers =
    baseHeaders || signalHeaders
      ? Object.fromEntries(
          [...Object.entries(baseHeaders ?? {}), ...Object.entries(signalHeaders ?? {})].map(([key, val]) => [
            key.toLowerCase(),
            val,
          ]),
        )
      : undefined

  return { url, headers, compression, serialization }
}

export function resource(app: App = { client: "opencode", version: "unknown", channel: "local" }): {
  serviceName: string
  serviceVersion: string
  attributes: Record<string, string>
} {
  return {
    serviceName: env("OTEL_SERVICE_NAME") ?? "opencode",
    serviceVersion: env("OTEL_SERVICE_VERSION") ?? app.version,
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
  const config = signalConfig("LOGS", "/v1/logs", options)
  if (!config) return []
  return [
    OtlpLogger.make({
      url: config.url,
      resource: resource(app),
      headers: config.headers,
      compression: config.compression,
    }).pipe(Effect.provide(config.serialization)),
  ]
}

export function tracingLayer(options: Options | undefined, app: App) {
  const config = signalConfig("TRACES", "/v1/traces", options)
  if (!config) return Layer.empty
  return Layer.effect(
    Tracer.Tracer,
    OtlpTracer.make({
      url: config.url,
      resource: resource(app),
      headers: config.headers,
      compression: config.compression,
    }),
  ).pipe(
    Layer.provide(config.serialization),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(OtlpExporter.layerFlusher),
  )
}

export * as Otlp from "./otlp.js"
