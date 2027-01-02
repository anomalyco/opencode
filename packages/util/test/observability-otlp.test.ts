import { afterEach, beforeEach, expect, test } from "bun:test"
import { Effect, Layer, Logger, Tracer } from "effect"
import { FetchHttpClient } from "effect/http"
import { OtlpExporter } from "effect/observability"
import { Otlp } from "../src/observability/otlp.js"

const OTEL_KEYS = [
  "OTEL_SDK_DISABLED",
  "OTEL_TRACES_EXPORTER",
  "OTEL_LOGS_EXPORTER",
  "OTEL_EXPORTER_OTLP_ENDPOINT",
  "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
  "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
  "OTEL_EXPORTER_OTLP_HEADERS",
  "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
  "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
  "OTEL_EXPORTER_OTLP_PROTOCOL",
  "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
  "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL",
  "OTEL_EXPORTER_OTLP_COMPRESSION",
  "OTEL_EXPORTER_OTLP_TRACES_COMPRESSION",
  "OTEL_EXPORTER_OTLP_LOGS_COMPRESSION",
  "OTEL_SERVICE_NAME",
  "OTEL_SERVICE_VERSION",
] as const

const savedEnv = new Map<string, string | undefined>()

beforeEach(() => {
  savedEnv.clear()
  for (const key of OTEL_KEYS) {
    savedEnv.set(key, process.env[key])
    delete process.env[key]
  }
})

afterEach(() => {
  for (const [key, value] of savedEnv) {
    if (value === undefined) delete process.env[key]
    else process.env[key] = value
  }
})

const app = { client: "test", version: "1.0.0", channel: "local" }

test("exports a span through the configured OTLP trace endpoint", async () => {
  const requests: unknown[] = []
  const headers: Headers[] = []
  const paths: string[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      paths.push(new URL(request.url).pathname)
      headers.push(request.headers)
      requests.push(await request.json())
      return Response.json({})
    },
  })

  try {
    process.env.OTEL_EXPORTER_OTLP_PROTOCOL = "http/json"
    const tracing = Otlp.tracingLayer(
      {
        endpoint: `${server.url.origin}/`,
        headers:
          "x-otel-test=present, Authorization=Bearer%20test-token, x-label=one%2Ctwo, x-b64 = abc%3D%3D , x-raw=a==, x-key%2denc=ok, flag, =empty, x-bad=%ZZ, x-crlf=a%0d%0ab, x-lf%0a=b, x-check=%E2%9C%93, x%20bad=1, x-nul=a%00b, x-ctl=a%01b",
      },
      { client: "test", version: "1.0.0", channel: "local" },
    )
    const tracer = await Effect.service(Tracer.Tracer).pipe(
      Effect.withSpan("otlp-smoke"),
      Effect.provide(tracing),
      Effect.scoped,
      Effect.runPromise,
    )
    expect(tracer.context).toBeUndefined()

    expect(requests).toHaveLength(1)
    expect(paths).toEqual(["/v1/traces"])
    expect(headers[0]?.get("content-type")).toContain("application/json")
    expect(headers[0]?.get("x-otel-test")).toBe("present")
    expect(headers[0]?.get("authorization")).toBe("Bearer test-token")
    expect(headers[0]?.get("x-label")).toBe("one,two")
    expect(headers[0]?.get("x-b64")).toBe("abc==")
    expect(headers[0]?.get("x-raw")).toBe("a==")
    expect(headers[0]?.get("x-key-enc")).toBe("ok")
    expect(headers[0]?.has("flag")).toBe(false)
    expect(headers[0]?.has("x-bad")).toBe(false)
    expect(headers[0]?.has("x-crlf")).toBe(false)
    expect(headers[0]?.has("x-check")).toBe(false)
    expect(headers[0]?.has("x-nul")).toBe(false)
    expect(headers[0]?.has("x-ctl")).toBe(false)
    expect([...(headers[0]?.keys() ?? [])]).not.toContain("x bad")
    expect(requests[0]).toMatchObject({
      resourceSpans: [
        {
          resource: {
            attributes: expect.arrayContaining([{ key: "service.name", value: { stringValue: "opencode" } }]),
          },
          scopeSpans: [{ spans: [expect.objectContaining({ name: "otlp-smoke" })] }],
        },
      ],
    })
  } finally {
    server.stop(true)
  }
})

test("normalizes trailing slashes and decodes headers for OTLP logs", async () => {
  const app = { client: "test", version: "1.0.0", channel: "local" }
  expect(Otlp.loggers({ endpoint: "///" }, app)).toEqual([])
  expect(Otlp.tracingLayer({ endpoint: "///" }, app)).toBe(Layer.empty)

  const seen: { path: string; auth: string | null; contentType: string | null }[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      seen.push({
        path: new URL(request.url).pathname,
        auth: request.headers.get("authorization"),
        contentType: request.headers.get("content-type"),
      })
      await request.arrayBuffer()
      return Response.json({})
    },
  })

  try {
    const logs = Logger.layer(
      Otlp.loggers({ endpoint: `${server.url.origin}///`, headers: "Authorization=Bearer%20log-token" }, app),
      { mergeWithExisting: false },
    ).pipe(Layer.provide(FetchHttpClient.layer), Layer.provide(OtlpExporter.layerFlusher))
    await Effect.logInfo("otlp-log-smoke").pipe(Effect.provide(logs), Effect.scoped, Effect.runPromise)
    expect(seen).toEqual([{ path: "/v1/logs", auth: "Bearer log-token", contentType: "application/x-protobuf" }])
  } finally {
    server.stop(true)
  }
})

test("defaults OTLP traces and logs to uncompressed http/protobuf", async () => {
  const seen: { path: string; contentType: string | null; contentEncoding: string | null; size: number }[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const body = await request.arrayBuffer()
      seen.push({
        path: new URL(request.url).pathname,
        contentType: request.headers.get("content-type"),
        contentEncoding: request.headers.get("content-encoding"),
        size: body.byteLength,
      })
      return new Response(null, { status: 200 })
    },
  })

  try {
    const options = { endpoint: server.url.origin }
    await Effect.void.pipe(
      Effect.withSpan("default-proto-span", { attributes: { pad: "x".repeat(2048) } }),
      Effect.provide(Otlp.tracingLayer(options, app)),
      Effect.scoped,
      Effect.runPromise,
    )
    const logs = Logger.layer(Otlp.loggers(options, app), { mergeWithExisting: false }).pipe(
      Layer.provide(FetchHttpClient.layer),
      Layer.provide(OtlpExporter.layerFlusher),
    )
    await Effect.logInfo("y".repeat(2048)).pipe(Effect.provide(logs), Effect.scoped, Effect.runPromise)

    expect(seen).toHaveLength(2)
    expect(seen[0]).toMatchObject({ path: "/v1/traces", contentType: "application/x-protobuf", contentEncoding: null })
    expect(seen[0]!.size).toBeGreaterThan(0)
    expect(seen[1]).toMatchObject({ path: "/v1/logs", contentType: "application/x-protobuf", contentEncoding: null })
    expect(seen[1]!.size).toBeGreaterThan(0)
  } finally {
    server.stop(true)
  }
})

test("respects OTEL_SDK_DISABLED, signal exporters, and unsupported protocols", () => {
  const options = { endpoint: "http://127.0.0.1:4318" }

  process.env.OTEL_SDK_DISABLED = " TRUE "
  expect(Otlp.loggers(options, app)).toEqual([])
  expect(Otlp.tracingLayer(options, app)).toBe(Layer.empty)

  process.env.OTEL_SDK_DISABLED = "1"
  expect(Otlp.loggers(options, app)).toHaveLength(1)
  expect(Otlp.tracingLayer(options, app)).not.toBe(Layer.empty)
  delete process.env.OTEL_SDK_DISABLED

  process.env.OTEL_LOGS_EXPORTER = "none"
  process.env.OTEL_TRACES_EXPORTER = "console, OTLP"
  expect(Otlp.loggers(options, app)).toEqual([])
  expect(Otlp.tracingLayer(options, app)).not.toBe(Layer.empty)

  process.env.OTEL_LOGS_EXPORTER = "  "
  process.env.OTEL_TRACES_EXPORTER = "console"
  expect(Otlp.loggers(options, app)).toHaveLength(1)
  expect(Otlp.tracingLayer(options, app)).toBe(Layer.empty)
  delete process.env.OTEL_LOGS_EXPORTER
  delete process.env.OTEL_TRACES_EXPORTER

  process.env.OTEL_EXPORTER_OTLP_PROTOCOL = "grpc"
  expect(Otlp.loggers(options, app)).toEqual([])
  expect(Otlp.tracingLayer(options, app)).toBe(Layer.empty)

  process.env.OTEL_EXPORTER_OTLP_TRACES_PROTOCOL = "http/json"
  expect(Otlp.loggers(options, app)).toEqual([])
  expect(Otlp.tracingLayer(options, app)).not.toBe(Layer.empty)
})

test("supports per-signal endpoints, merged headers, protobuf, and gzip", async () => {
  const seen: { path: string; headers: Headers; bytes: Uint8Array<ArrayBuffer> }[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      seen.push({
        path: new URL(request.url).pathname,
        headers: request.headers,
        bytes: new Uint8Array(await request.arrayBuffer()),
      })
      return new Response(null, { status: 200 })
    },
  })

  try {
    // Traces-only endpoint without base endpoint enables traces only and uses the exact path.
    process.env.OTEL_EXPORTER_OTLP_TRACES_ENDPOINT = `${server.url.origin}/custom/traces`
    process.env.OTEL_EXPORTER_OTLP_TRACES_HEADERS = "authorization=Bearer%20trace, x-trace=1"
    process.env.OTEL_EXPORTER_OTLP_PROTOCOL = "http/protobuf"
    process.env.OTEL_EXPORTER_OTLP_COMPRESSION = "gzip"
    process.env.OTEL_EXPORTER_OTLP_TRACES_COMPRESSION = "none"

    expect(Otlp.loggers(undefined, app)).toEqual([])

    const tracing = Otlp.tracingLayer({ headers: "Authorization=Bearer%20base, x-base=1" }, app)
    await Effect.void.pipe(
      Effect.withSpan("proto-span", { attributes: { pad: "x".repeat(2048) } }),
      Effect.provide(tracing),
      Effect.scoped,
      Effect.runPromise,
    )

    expect(seen).toHaveLength(1)
    expect(seen[0]?.path).toBe("/custom/traces")
    expect(seen[0]?.headers.get("content-type")).toBe("application/x-protobuf")
    expect(seen[0]?.headers.get("content-encoding")).toBeNull()
    expect(seen[0]?.headers.get("authorization")).toBe("Bearer trace")
    expect(seen[0]?.headers.get("x-base")).toBe("1")
    expect(seen[0]?.headers.get("x-trace")).toBe("1")

    // Logs override endpoint, headers, and protocol while inheriting gzip compression.
    process.env.OTEL_EXPORTER_OTLP_LOGS_ENDPOINT = `${server.url.origin}/custom/logs`
    process.env.OTEL_EXPORTER_OTLP_LOGS_HEADERS = "x-log=2"
    process.env.OTEL_EXPORTER_OTLP_LOGS_PROTOCOL = "http/json"

    const logs = Logger.layer(Otlp.loggers({ endpoint: "http://127.0.0.1:1", headers: "x-base=1" }, app), {
      mergeWithExisting: false,
    }).pipe(Layer.provide(FetchHttpClient.layer), Layer.provide(OtlpExporter.layerFlusher))
    await Effect.logInfo("y".repeat(2048)).pipe(Effect.provide(logs), Effect.scoped, Effect.runPromise)

    expect(seen).toHaveLength(2)
    expect(seen[1]?.path).toBe("/custom/logs")
    expect(seen[1]?.headers.get("content-type")).toContain("application/json")
    expect(seen[1]?.headers.get("content-encoding")).toBe("gzip")
    expect(seen[1]?.headers.get("x-base")).toBe("1")
    expect(seen[1]?.headers.get("x-log")).toBe("2")
    const decoded = JSON.parse(new TextDecoder().decode(Bun.gunzipSync(seen[1]!.bytes)))
    expect(decoded.resourceLogs).toHaveLength(1)
  } finally {
    server.stop(true)
  }
})

test("overrides serviceName and serviceVersion from env when non-empty", () => {
  expect(Otlp.resource(app)).toMatchObject({ serviceName: "opencode", serviceVersion: "1.0.0" })

  process.env.OTEL_SERVICE_NAME = "   "
  process.env.OTEL_SERVICE_VERSION = ""
  expect(Otlp.resource(app)).toMatchObject({ serviceName: "opencode", serviceVersion: "1.0.0" })

  process.env.OTEL_SERVICE_NAME = "custom-opencode"
  process.env.OTEL_SERVICE_VERSION = "9.9.9"
  expect(Otlp.resource(app)).toMatchObject({ serviceName: "custom-opencode", serviceVersion: "9.9.9" })
})
