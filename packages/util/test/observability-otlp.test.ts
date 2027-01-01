import { expect, test } from "bun:test"
import { Effect, Layer, Logger, Tracer } from "effect"
import { FetchHttpClient } from "effect/http"
import { OtlpExporter, OtlpSerialization } from "effect/observability"
import { Otlp } from "../src/observability/otlp.js"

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

  const seen: { path: string; auth: string | null }[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      seen.push({ path: new URL(request.url).pathname, auth: request.headers.get("authorization") })
      await request.arrayBuffer()
      return Response.json({})
    },
  })

  try {
    const logs = Logger.layer(
      Otlp.loggers({ endpoint: `${server.url.origin}///`, headers: "Authorization=Bearer%20log-token" }, app),
      { mergeWithExisting: false },
    ).pipe(
      Layer.provide(OtlpSerialization.layerJson),
      Layer.provide(FetchHttpClient.layer),
      Layer.provide(OtlpExporter.layerFlusher),
    )
    await Effect.logInfo("otlp-log-smoke").pipe(Effect.provide(logs), Effect.scoped, Effect.runPromise)
    expect(seen).toEqual([{ path: "/v1/logs", auth: "Bearer log-token" }])
  } finally {
    server.stop(true)
  }
})
