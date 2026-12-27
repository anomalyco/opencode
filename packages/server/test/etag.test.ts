import fs from "node:fs/promises"
import path from "node:path"
import { expect, test } from "bun:test"
import { Effect, Stream } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { etagMiddleware } from "../src/middleware/etag"
import { startServer } from "./fixture/server"

function runMiddleware(
  url: string,
  response: HttpServerResponse.HttpServerResponse,
  options: { method?: string; headers?: Record<string, string> } = {},
) {
  const request = HttpServerRequest.fromWeb(
    new Request(new URL(url, "http://localhost"), {
      method: options.method ?? "GET",
      headers: options.headers,
    }),
  )
  return Effect.runPromise(
    etagMiddleware(Effect.succeed(response)).pipe(Effect.provideService(HttpServerRequest.HttpServerRequest, request)),
  )
}

test("emits weak ETag, Cache-Control, and Vary on allowlisted GET/HEAD JSON and returns 304 on weak match", async () => {
  const payload = { data: [{ id: "m1" }] }
  const first = await runMiddleware("/api/model", HttpServerResponse.jsonUnsafe(payload))
  expect(first.status).toBe(200)
  const etag = first.headers["etag"]
  expect(etag).toMatch(/^W\/"[A-Za-z0-9_-]+"$/)
  expect(first.headers["cache-control"]).toBe("no-cache")
  expect(first.headers["vary"]).toBe("Accept-Encoding, Authorization, X-OpenCode-Directory")

  const strong = etag!.slice(2)
  for (const ifNoneMatch of [etag!, strong, "*", `"other", ${etag!}`, `w/${strong}`]) {
    const hit = await runMiddleware("/api/model", HttpServerResponse.jsonUnsafe(payload), {
      headers: { "if-none-match": ifNoneMatch },
    })
    expect(hit.status).toBe(304)
    expect(hit.body._tag).toBe("Empty")
    expect(hit.headers["etag"]).toBe(etag)
    expect(hit.headers["cache-control"]).toBe("no-cache")
    expect(hit.headers["vary"]).toBe("Accept-Encoding, Authorization, X-OpenCode-Directory")
  }

  const headHit = await runMiddleware("/api/model", HttpServerResponse.jsonUnsafe(payload), {
    method: "HEAD",
    headers: { "if-none-match": etag! },
  })
  expect(headHit.status).toBe(304)

  const withCommaTag = await runMiddleware("/api/model", HttpServerResponse.jsonUnsafe(payload), {
    headers: { "if-none-match": `"a,*,b", ${etag!}` },
  })
  expect(withCommaTag.status).toBe(304)

  for (const nonMatch of [
    'W/"different"',
    'W/"a,*,b"',
    '"foo, bar"',
    '"unclosed, *',
    `${etag!}, "unclosed`,
    '"other", *',
    '"a" "b"',
  ]) {
    const miss = await runMiddleware("/api/model", HttpServerResponse.jsonUnsafe(payload), {
      headers: { "if-none-match": nonMatch },
    })
    expect(miss.status).toBe(200)
  }
})

test("merges existing Vary tokens without duplicates and preserves wildcard Vary", async () => {
  const merged = await runMiddleware(
    "/api/config",
    HttpServerResponse.jsonUnsafe({ ok: true }, { headers: { vary: "Origin, accept-encoding" } }),
  )
  expect(merged.headers["vary"]).toBe("Origin, accept-encoding, Authorization, X-OpenCode-Directory")

  const wildcard = await runMiddleware(
    "/api/config",
    HttpServerResponse.jsonUnsafe({ ok: true }, { headers: { vary: "Origin, *" } }),
  )
  expect(wildcard.headers["vary"]).toBe("*")
})

test("skips mutations, unallowlisted paths, existing ETag, no-store, streams, encoded, and >2 MiB bodies", async () => {
  const json = () => HttpServerResponse.jsonUnsafe({ ok: true })
  const skipped = [
    await runMiddleware("/api/config", json(), { method: "POST" }),
    await runMiddleware("/api/config/secret", json()),
    await runMiddleware("/api/config;anything", json()),
    await runMiddleware("/api/config;v=1?x=1", json()),
    await runMiddleware("/api/event", json()),
    await runMiddleware("/api/config", HttpServerResponse.jsonUnsafe({ ok: false }, { status: 404 })),
    await runMiddleware("/api/config", HttpServerResponse.jsonUnsafe({ ok: true }, { headers: { "cache-control": "private, no-store" } })),
    await runMiddleware("/api/config", HttpServerResponse.jsonUnsafe({ ok: true }, { headers: { "content-encoding": "gzip" } })),
    await runMiddleware("/api/config", HttpServerResponse.text("plain")),
    await runMiddleware("/api/config", HttpServerResponse.stream(Stream.empty, { contentType: "application/json" })),
    await runMiddleware(
      "/api/config",
      HttpServerResponse.uint8Array(new Uint8Array(2 * 1024 * 1024 + 1).fill(0x20), { contentType: "application/json" }),
    ),
  ]
  for (const res of skipped) {
    expect(res.headers["etag"]).toBeUndefined()
  }

  const existing = await runMiddleware(
    "/api/config",
    HttpServerResponse.jsonUnsafe({ ok: true }, { headers: { etag: '"keep-me"' } }),
  )
  expect(existing.headers["etag"]).toBe('"keep-me"')
})

it.live("distinguishes directories, preserves weak ETag across gzip, skips gzip on 304, exposes CORS headers, and leaves /api/event untouched", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-etag-endpoint-")))
    const globalDir = path.join(tmp.path, "global")
    const projectA = path.join(tmp.path, "project-a")
    const projectB = path.join(tmp.path, "project-b")
    yield* Effect.promise(() =>
      Promise.all([
        fs.mkdir(globalDir, { recursive: true }),
        fs.mkdir(projectA, { recursive: true }),
        fs.mkdir(projectB, { recursive: true }),
      ]),
    )
    const permissions = Array.from({ length: 30 }, (_, i) => ({
      action: "shell",
      resource: `echo item-${i}-${"x".repeat(40)}`,
      effect: "allow",
    }))
    yield* Effect.promise(() =>
      Promise.all([
        fs.writeFile(path.join(projectA, "opencode.json"), JSON.stringify({ permissions })),
        fs.writeFile(
          path.join(projectB, "opencode.json"),
          JSON.stringify({ permissions: [{ action: "shell", resource: "pwd", effect: "ask" }] }),
        ),
      ]),
    )
    const server = yield* startServer(globalDir)

    const urlA = new URL("/api/config", server.base)
    urlA.searchParams.set("location[directory]", projectA)
    const resA = yield* Effect.promise(() =>
      fetch(urlA, {
        headers: { ...server.headers, "accept-encoding": "gzip", origin: "http://localhost:3001" },
      }),
    )
    expect(resA.status).toBe(200)
    expect(resA.headers.get("content-encoding")).toBe("gzip")
    const etagA = resA.headers.get("etag")
    expect(etagA).toMatch(/^W\/"[A-Za-z0-9_-]+"$/)
    expect(resA.headers.get("access-control-expose-headers")?.toLowerCase()).toContain("etag")
    expect(resA.headers.get("access-control-expose-headers")?.toLowerCase()).toContain("vary")
    const varyA = resA.headers.get("vary")?.toLowerCase() ?? ""
    expect(varyA).toContain("accept-encoding")
    expect(varyA).toContain("authorization")
    expect(varyA).toContain("x-opencode-directory")
    expect(varyA).toContain("origin")

    const resA304 = yield* Effect.promise(() =>
      fetch(urlA, {
        headers: { ...server.headers, "accept-encoding": "gzip", "if-none-match": etagA! },
      }),
    )
    expect(resA304.status).toBe(304)
    expect(yield* Effect.promise(() => resA304.text())).toBe("")
    expect(resA304.headers.get("content-encoding")).toBeNull()
    expect(resA304.headers.get("etag")).toBe(etagA)
    expect(resA304.headers.get("cache-control")).toBe("no-cache")

    const resB = yield* Effect.promise(() =>
      fetch(new URL("/api/config", server.base), {
        headers: { ...server.headers, "x-opencode-directory": encodeURIComponent(projectB) },
      }),
    )
    expect(resB.status).toBe(200)
    const etagB = resB.headers.get("etag")
    expect(etagB).toMatch(/^W\/"[A-Za-z0-9_-]+"$/)
    expect(etagB).not.toBe(etagA)

    const preflight = yield* Effect.promise(() =>
      fetch(new URL("/api/config", server.base), {
        method: "OPTIONS",
        headers: {
          origin: "http://localhost:3001",
          "access-control-request-method": "GET",
          "access-control-request-headers": "if-none-match",
        },
      }),
    )
    expect(preflight.status).toBe(204)
    expect(preflight.headers.get("access-control-allow-headers")?.toLowerCase()).toContain("if-none-match")

    const event = yield* Effect.promise(() =>
      fetch(new URL("/api/event", server.base), { headers: server.headers }),
    )
    expect(event.status).toBe(200)
    expect(event.headers.get("etag")).toBeNull()
    yield* Effect.promise(() => event.body?.cancel() ?? Promise.resolve())
  }),
)
