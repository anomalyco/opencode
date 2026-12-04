import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { expect, test } from "bun:test"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Clock, Context, Effect, Option, Tracer } from "effect"
import { HttpEffect, HttpMiddleware, HttpRouter, HttpServer, HttpServerRequest } from "effect/http"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerAuth } from "../src/auth"
import { makeMediaTicket } from "../src/handlers/media"
import { ServerProcess } from "../src/process"
import { parseMediaTicketUrl } from "../src/media-ticket"
import { serveRoutes } from "./fixture/routes"

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const pngHash = createHash("sha256").update(Buffer.from(png, "base64")).digest("hex")
const authHeaders = { authorization: `Basic ${btoa("opencode:secret")}` }

const user: SessionMessageInfo = {
  id: "msg_media_ticket_user",
  type: "user",
  text: "See attached",
  files: [{ data: png, mime: "image/png", source: { type: "inline" }, name: "shot.png" }],
  time: { created: 100 },
}

const boot = Effect.fnUntraced(function* (password?: string) {
  const dir = yield* tmpdirScoped("opencode-media-ticket-")
  const project = path.join(dir.path, "project")
  const global = path.join(dir.path, "global")
  yield* Effect.promise(async () => {
    await fs.mkdir(project, { recursive: true })
    await fs.mkdir(global, { recursive: true })
    await fs.writeFile(path.join(project, "clip.mp4"), "0123456789")
    await fs.writeFile(path.join(project, "other.mp4"), "abcdefghij")
  })
  const server = yield* serveRoutes({
    app: { version: "test" },
    database: { path: path.join(dir.path, "opencode.db") },
    config: {
      directory: global,
      project: false,
      content: JSON.stringify({ experimental: { media_blob: true } }),
    },
    ...(password === undefined ? {} : { password }),
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  return { dir: dir.path, project, global, server }
})

type Server = Effect.Success<ReturnType<typeof serveRoutes>>

const request = (server: Server, route: string, init?: RequestInit) =>
  Effect.promise(async () => {
    const response = await server.handler(new Request(`http://opencode.local${route}`, init))
    return { status: response.status, headers: response.headers, body: Buffer.from(await response.arrayBuffer()) }
  })

const mint = (server: Server, url: string, headers: Record<string, string> = {}) =>
  Effect.promise(async () => {
    const response = await server.fetch("http://opencode.local/api/experimental/media/ticket", {
      method: "POST",
      headers: { ...authHeaders, "content-type": "application/json", "x-opencode-ticket": "1", ...headers },
      body: JSON.stringify({ url }),
    })
    return {
      status: response.status,
      body: (await response.json()) as { data: { ticket?: string; expiresAt?: number } },
    }
  })

const withTicket = (url: string, ticket: string) =>
  `${url}${url.includes("?") ? "&" : "?"}ticket=${encodeURIComponent(ticket)}`

test("only the media read routes can be ticketed, and fs.read requires location[directory]", () => {
  // A trailing slash is the same Location, and the ticket records the canonical directory.
  expect(parseMediaTicketUrl("/api/fs/read/a%20b.txt?location[directory]=/work/")).toEqual({
    route: "fs.read",
    path: "a b.txt",
    directory: "/work",
  })
  expect(parseMediaTicketUrl("/api/experimental/blob/blob_x/content")).toEqual({
    route: "blob.content",
    id: "blob_x",
  })
  expect(parseMediaTicketUrl("/api/experimental/blob/blob%2Fx/content")).toBeUndefined()
  expect(parseMediaTicketUrl(`/api/experimental/media/${pngHash}`)).toEqual({
    route: "media.get",
    hash: pngHash,
  })

  for (const rejected of [
    "https://evil.com/api/fs/read/a",
    "//evil.com/api/fs/read/a",
    "/api/session",
    "/api/experimental/fs/write?path=a",
    "/api/experimental/machine/file/read?path=/work/clip.mp4",
    "/api/fs/read/",
    "/api/fs/read/clip.mp4",
    "/api/fs/read/clip.mp4?location[directory]=",
    `/api/experimental/media/${"A".repeat(64)}`,
    "/api/fs/read/a\r\nHost: evil.com",
  ])
    expect({ rejected, target: parseMediaTicketUrl(rejected) }).toEqual({ rejected, target: undefined })
})

it.live("a media ticket reads one file across Range and HEAD requests and never another file or directory", () =>
  Effect.gen(function* () {
    const { dir, project, server } = yield* boot("secret")
    const read = (file: string, directory = project) =>
      `/api/fs/read/${encodeURIComponent(file)}?${new URLSearchParams({ "location[directory]": directory })}`

    const minted = yield* mint(server, read("clip.mp4"))
    expect(minted.status).toBe(200)
    const ticket = minted.body.data.ticket
    if (!ticket) throw new Error("Expected a media ticket")
    expect(minted.body.data.expiresAt).toBeGreaterThan(Date.now())

    const full = yield* request(server, withTicket(read("clip.mp4"), ticket))
    expect(full.status).toBe(200)
    expect(full.body.toString()).toBe("0123456789")
    expect(full.headers.get("cache-control")).toBe("private, no-cache, no-transform")
    expect(full.headers.get("referrer-policy")).toBe("no-referrer")

    // The same ticket serves every Range seek a media element makes.
    const partial = yield* request(server, withTicket(read("clip.mp4"), ticket), { headers: { Range: "bytes=2-5" } })
    expect(partial.status).toBe(206)
    expect(partial.body.toString()).toBe("2345")
    expect(partial.headers.get("content-range")).toBe("bytes 2-5/10")

    const head = yield* request(server, withTicket(read("clip.mp4"), ticket), { method: "HEAD" })
    expect(head.status).toBe(200)
    expect(head.headers.get("content-length")).toBe("10")
    expect(head.body.byteLength).toBe(0)

    const wrongFile = yield* request(server, withTicket(read("other.mp4"), ticket))
    expect(wrongFile.status).toBe(401)
    expect(wrongFile.body.toString()).not.toBe("abcdefghij")

    const wrongDirectory = yield* request(server, withTicket(read("clip.mp4", dir), ticket))
    expect(wrongDirectory.status).toBe(401)

    // A ticket authorizes reads only: the write route it names still wants credentials.
    const write = yield* request(
      server,
      `/api/experimental/fs/write?path=clip.mp4&ticket=${encodeURIComponent(ticket)}`,
      {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({}),
      },
    )
    expect(write.status).toBe(401)
  }),
)

it.live("a media ticket reads one blob's bytes with Range and a matching HEAD", () =>
  Effect.gen(function* () {
    const { server } = yield* boot("secret")
    const created = yield* Effect.promise(async () => {
      const response = await server.fetch("http://opencode.local/api/experimental/blob", {
        method: "POST",
        headers: { ...authHeaders, "content-type": "text/plain" },
        body: "abcdefghij",
      })
      return (await response.json()) as { data: { id: string } }
    })
    const route = `/api/experimental/blob/${created.data.id}/content`

    const minted = yield* mint(server, route)
    expect(minted.status).toBe(200)
    const ticket = minted.body.data.ticket
    if (!ticket) throw new Error("Expected a media ticket")

    const full = yield* request(server, withTicket(route, ticket))
    expect(full.status).toBe(200)
    expect(full.body.toString()).toBe("abcdefghij")
    expect(full.headers.get("referrer-policy")).toBe("no-referrer")

    const partial = yield* request(server, withTicket(route, ticket), { headers: { Range: "bytes=2-4" } })
    expect(partial.status).toBe(206)
    expect(partial.body.toString()).toBe("cde")

    const head = yield* request(server, withTicket(route, ticket), { method: "HEAD" })
    expect(head.status).toBe(200)
    expect(head.headers.get("content-length")).toBe("10")

    const other = yield* mint(server, "/api/experimental/blob/blob_0123456789abABCDEFGHIJKLMN/content")
    const otherTicket = other.body.data.ticket
    if (!otherTicket) throw new Error("Expected a media ticket")
    expect((yield* request(server, withTicket(route, otherTicket))).status).toBe(401)

    // A ticket authorizes reads only, even on the blob routes.
    const blobRoute = `/api/experimental/blob/${created.data.id}?ticket=${encodeURIComponent(ticket)}`
    expect((yield* request(server, blobRoute, { method: "DELETE" })).status).toBe(401)
    expect(
      (yield* request(server, blobRoute, {
        method: "PATCH",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: "renamed" }),
      })).status,
    ).toBe(401)
  }),
)

it.effect("minting reads the caller's clock, so a ticket expires one hour after it is issued", () =>
  Effect.gen(function* () {
    const config = { password: Option.some("secret"), username: "opencode" }
    const ticket = yield* makeMediaTicket.pipe(Effect.provideService(ServerAuth.Config, config))
    const request = HttpServerRequest.fromWeb(
      new Request("http://localhost/api/experimental/media/ticket", {
        method: "POST",
        headers: { "x-opencode-ticket": "1" },
      }),
    )
    const minted = yield* ticket("/api/fs/read/clip.mp4?location[directory]=/work", request)
    const issued = "ticket" in minted.data ? minted.data.ticket : undefined
    if (!issued) throw new Error("Expected a media ticket")
    const target = parseMediaTicketUrl("/api/fs/read/clip.mp4?location[directory]=/work")
    if (!target) throw new Error("Expected an fs read target")

    expect(ServerAuth.verifyMediaTicket(issued, target, config, yield* Clock.currentTimeMillis)).toBe(true)
    yield* TestClock.adjust("1 hour")
    expect(ServerAuth.verifyMediaTicket(issued, target, config, yield* Clock.currentTimeMillis)).toBe(false)
  }),
)

it.live("a media ticket reads one referenced media blob and nothing else", () =>
  Effect.gen(function* () {
    const { project, server } = yield* boot("secret")
    const client = OpenCode.make({
      baseUrl: "http://opencode.local",
      headers: authHeaders,
      fetch: Object.assign(
        (input: string | URL | Request, init?: RequestInit) => server.handler(new Request(input, init)),
        {
          preconnect: fetch.preconnect,
        },
      ),
    })
    const sessionID = Session.ID.create()
    yield* Effect.promise(async () => {
      const template = await client.session.create({ title: "Media ticket", location: { directory: project } })
      await client.experimental.session.import({ info: { ...template, id: sessionID }, messages: [user] })
    })

    const route = `/api/experimental/media/${pngHash}`
    const minted = yield* mint(server, route)
    expect(minted.status).toBe(200)
    const ticket = minted.body.data.ticket
    if (!ticket) throw new Error("Expected a media ticket")

    const full = yield* request(server, withTicket(route, ticket))
    expect(full.status).toBe(200)
    expect(full.body.toString("base64")).toBe(png)
    expect(full.headers.get("referrer-policy")).toBe("no-referrer")

    const other = yield* mint(server, `/api/experimental/media/${"0".repeat(64)}`)
    const otherTicket = other.body.data.ticket
    if (!otherTicket) throw new Error("Expected a media ticket")
    expect((yield* request(server, withTicket(route, otherTicket))).status).toBe(401)
  }),
)

it.live("an expired ticket is unauthorized while a fresh one for the same URL reads the file", () =>
  Effect.gen(function* () {
    const { project, server } = yield* boot("secret")
    const route = `/api/fs/read/clip.mp4?${new URLSearchParams({ "location[directory]": project })}`
    const target = parseMediaTicketUrl(route)
    if (!target) throw new Error("Expected an fs read target")
    const config = { password: Option.some("secret"), username: "opencode" }

    const expired = ServerAuth.issueMediaTicket(target, config, Date.now() - 2 * 60 * 60 * 1000)
    if (!expired) throw new Error("Expected a media ticket")
    const rejected = yield* request(server, withTicket(route, expired.ticket))
    expect(rejected.status).toBe(401)
    expect(JSON.parse(rejected.body.toString())._tag).toBe("UnauthorizedError")

    // The server's own clock is the only difference: one hour later the same ticket stops working.
    const fresh = ServerAuth.issueMediaTicket(target, config, Date.now())
    if (!fresh) throw new Error("Expected a media ticket")
    expect((yield* request(server, withTicket(route, fresh.ticket))).status).toBe(200)
  }),
)

it.live("minting a ticket requires the page header, an allowed origin, and a media read URL", () =>
  Effect.gen(function* () {
    const { server } = yield* boot("secret")

    for (const url of [
      "https://evil.com/api/fs/read/a",
      "//evil.com/api/fs/read/a",
      "/api/session",
      "/api/experimental/fs/write?path=a",
      "/api/fs/read/clip.mp4",
    ]) {
      // Even with x-opencode-directory on the mint request, fs.read without location[directory] is rejected.
      const response = yield* mint(server, url, { "x-opencode-directory": "/work" })
      expect({ url, status: response.status }).toEqual({ url, status: 400 })
    }

    const post = (headers: Record<string, string>) =>
      Effect.promise(async () => {
        const response = await server.fetch("http://opencode.local/api/experimental/media/ticket", {
          method: "POST",
          headers: { ...authHeaders, "content-type": "application/json", ...headers },
          body: JSON.stringify({ url: "/api/fs/read/clip.mp4?location[directory]=/work" }),
        })
        return response.status
      })
    expect(yield* post({})).toBe(403)
    expect(yield* post({ "x-opencode-ticket": "0" })).toBe(403)
    expect(yield* post({ "x-opencode-ticket": "1", origin: "https://evil.com" })).toBe(403)
  }),
)

it.live("without a password a ticket request succeeds with no ticket", () =>
  Effect.gen(function* () {
    const { server } = yield* boot()
    const response = yield* mint(server, "/api/fs/read/clip.mp4?location[directory]=/work")
    expect(response.status).toBe(200)
    expect(response.body).toEqual({ data: {} })
  }),
)

it.live("mints a ticket through the generated client and redacts query credentials from server trace spans", () => {
  const spans: Tracer.NativeSpan[] = []
  const tracer = Tracer.make({
    span(options) {
      const span = new Tracer.NativeSpan(options)
      spans.push(span)
      return span
    },
  })
  return Effect.gen(function* () {
    const { project, server } = yield* boot("secret")
    const client = OpenCode.make({
      baseUrl: "http://opencode.local",
      headers: authHeaders,
      fetch: Object.assign(
        (input: string | URL | Request, init?: RequestInit) => server.handler(new Request(input, init)),
        {
          preconnect: fetch.preconnect,
        },
      ),
    })
    const route = `/api/fs/read/clip.mp4?${new URLSearchParams({ "location[directory]": project })}`
    const issued = yield* Effect.promise(() =>
      client.experimental.media.ticket({ "x-opencode-ticket": "1", url: route }),
    )
    const ticket = issued.ticket
    if (!ticket) throw new Error("Expected a media ticket from the generated client")

    const tracedHandler = Context.get(server.context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(HttpMiddleware.tracer, HttpEffect.toWebHandlerWith(Context.add(server.context, Tracer.Tracer, tracer)))
    spans.length = 0
    const secretAuth = btoa("opencode:secret")
    const res = yield* Effect.promise(async () => {
      const response = await tracedHandler(
        new Request(`http://opencode.local${withTicket(route, ticket)}&auth_token=${encodeURIComponent(secretAuth)}`),
      )
      return { status: response.status, body: Buffer.from(await response.arrayBuffer()) }
    })
    expect(res.status).toBe(200)
    expect(res.body.toString()).toBe("0123456789")

    const httpSpan = spans.find((span) => span.attributes.get("url.path") === "/api/fs/read/clip.mp4")
    expect(httpSpan).toBeDefined()
    const urlFull = String(httpSpan?.attributes.get("url.full") ?? "")
    const urlQuery = String(httpSpan?.attributes.get("url.query") ?? "")
    expect(urlFull).toContain("ticket=REDACTED")
    expect(urlFull).toContain("auth_token=REDACTED")
    expect(urlQuery).toContain("ticket=REDACTED")
    expect(urlQuery).toContain("auth_token=REDACTED")
    expect(urlFull).not.toContain(ticket)
    expect(urlFull).not.toContain(secretAuth)
    expect(urlQuery).not.toContain(ticket)
    expect(urlQuery).not.toContain(secretAuth)
  }).pipe(Effect.withTracer(tracer))
})

it.live("ServerProcess serves a ticket-only media read without credentials and rejects invalid tickets", () =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped("opencode-media-process-")
    const project = path.join(dir.path, "project")
    yield* Effect.promise(async () => {
      await fs.mkdir(project, { recursive: true })
      await fs.writeFile(path.join(project, "clip.mp4"), "0123456789")
      await fs.writeFile(path.join(project, "other.mp4"), "abcdefghij")
    })
    const server = yield* ServerProcess.start<never, never>({
      hostname: "127.0.0.1",
      port: 0,
      password: "secret",
      app: { version: "test" },
      database: { path: path.join(dir.path, "opencode.db") },
      models: { fetch: false },
      fs: { filewatcher: false },
    })
    const baseUrl = HttpServer.formatAddress(server.address)
    const client = OpenCode.make({ baseUrl, headers: authHeaders })
    const route = `/api/fs/read/clip.mp4?${new URLSearchParams({ "location[directory]": project })}`
    const issued = yield* Effect.promise(() =>
      client.experimental.media.ticket({ "x-opencode-ticket": "1", url: route }),
    )
    const ticket = issued.ticket
    if (!ticket) throw new Error("Expected a media ticket")

    // Ticket-only GET, Range 206, and HEAD succeed with zero Authorization header or auth_token.
    const full = yield* Effect.promise(() => fetch(new URL(withTicket(route, ticket), baseUrl)))
    expect(full.status).toBe(200)
    expect(yield* Effect.promise(() => full.text())).toBe("0123456789")

    const partial = yield* Effect.promise(() =>
      fetch(new URL(withTicket(route, ticket), baseUrl), { headers: { Range: "bytes=1-4" } }),
    )
    expect(partial.status).toBe(206)
    expect(yield* Effect.promise(() => partial.text())).toBe("1234")

    const head = yield* Effect.promise(() => fetch(new URL(withTicket(route, ticket), baseUrl), { method: "HEAD" }))
    expect(head.status).toBe(200)
    expect(head.headers.get("content-length")).toBe("10")

    // Wrong file or bogus ticket still fails with 401.
    const otherRoute = `/api/fs/read/other.mp4?${new URLSearchParams({ "location[directory]": project })}`
    const wrong = yield* Effect.promise(() => fetch(new URL(withTicket(otherRoute, ticket), baseUrl)))
    expect(wrong.status).toBe(401)
    const bogus = yield* Effect.promise(() => fetch(new URL(withTicket(route, "1.bad"), baseUrl)))
    expect(bogus.status).toBe(401)
  }).pipe(Effect.scoped),
)
