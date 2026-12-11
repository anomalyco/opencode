import { Database as Sqlite } from "bun:sqlite"
import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import { createConnection } from "node:net"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode, type ExperimentalSessionAssetOutput, type SessionMessageInfo } from "@opencode/client"
import { BlobStore } from "@opencode/core/blob-store"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/schema/schema"
import { Session } from "@opencode/schema/session"
import type { Replacements } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Option, Stream } from "effect"
import { HttpServer, UrlParams } from "effect/http"
import { tempGlobalLayer } from "../../core/test/fixture/global"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerAuth } from "../src/auth"
import { ServerProcess } from "../src/process"
import { REDACTED_URL_PARAMS } from "../src/request-tracing"
import { serveRoutes } from "./fixture/routes"

// A one-pixel PNG and GIF, real images so the blob store sniffs the types it serves.
const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const gif = "R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="
// A minimal PDF: catalog, one page, a content stream and its font.
const pdf =
  "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCAzMDAgMzAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA0NyA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDQwIDI1MCBUZCAoUXVhcnRlcmx5IHJlcG9ydCkgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzMzggMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MDgKJSVFT0YK"
const pngBytes = new Uint8Array(Buffer.from(png, "base64"))
const gifBytes = new Uint8Array(Buffer.from(gif, "base64"))
const pdfBytes = new Uint8Array(Buffer.from(pdf, "base64"))
const utf8 = new TextEncoder()
const created = { created: 100 }
const inline = { type: "inline" } as const
const BASE = "http://opencode.local"
const CSP = "default-src 'none'; img-src 'self'; media-src 'self'; sandbox"
const sha = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")
const pngHash = sha(pngBytes)

type ServerLike = {
  readonly fetch: (input: string | URL, init?: RequestInit) => Promise<Response>
}

const request = (server: ServerLike, target: string, init?: RequestInit) =>
  server.fetch(`${BASE}${target}`, init)

const fetchEffect = (server: ServerLike, target: string, init?: RequestInit) =>
  Effect.promise(() => request(server, target, init))

const bytesOf = (response: Response) =>
  Effect.promise(() => response.arrayBuffer().then((body) => new Uint8Array(body)))

const jsonOf = (response: Response) => Effect.promise(() => response.json() as Promise<unknown>)

const contentPath = (sessionID: string, assetID: string) =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/${encodeURIComponent(assetID)}/content`

const ticketPath = (sessionID: string) =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/ticket`

const clientFor = (
  handler: (input: string | URL, init?: RequestInit) => Promise<Response>,
  headers?: Record<string, string>,
) =>
  OpenCode.make({
    baseUrl: BASE,
    headers,
    fetch: Object.assign(
      (input: string | URL | Request, init?: RequestInit) =>
        handler(input instanceof Request ? input.url : input, init),
      { preconnect: fetch.preconnect },
    ),
  })

const start = Effect.fnUntraced(function* (input: {
  readonly root: string
  readonly experimental: Record<string, boolean>
  readonly password?: string
  readonly overrides?: Replacements
}) {
  const directory = path.join(input.root, "project")
  const database = path.join(input.root, "opencode.db")
  const server = yield* serveRoutes(
    {
      app: { version: "test" },
      database: { path: database },
      ...(input.password === undefined ? {} : { password: input.password }),
      config: {
        directory: input.root,
        project: false,
        content: JSON.stringify({ experimental: input.experimental }),
      },
      models: { fetch: false },
      fs: { filewatcher: false },
    },
    [Global.node.replace(tempGlobalLayer), ...(input.overrides ?? [])],
  )
  return {
    ...server,
    directory,
    database,
    client: clientFor(
      server.fetch,
      input.password === undefined
        ? undefined
        : { authorization: `Basic ${btoa(`opencode:${input.password}`)}` },
    ),
  }
})

const seed = (client: ReturnType<typeof OpenCode.make>, directory: string, messages: SessionMessageInfo[]) =>
  Effect.promise(async () => {
    await fs.mkdir(directory, { recursive: true })
    const sessionID = Session.ID.create()
    const template = await client.session.create({ title: "Assets", location: { directory } })
    return client.experimental.session.import({
      info: { ...template, id: sessionID },
      location: { directory },
      messages,
    })
  })

const findAsset = (listed: ExperimentalSessionAssetOutput, id: string) => {
  const found = listed.data.find((asset) => asset.id === id)
  if (found === undefined) throw new Error(`Missing asset ${id}`)
  return found
}

it.live("serves blob-backed content with immutable validators, ranges and HEAD", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-blob-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: png, mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:file:0")
      const blobID = asset.blobID ?? ""
      expect(blobID).toMatch(/^blob_/)
      expect(asset.path).toBeUndefined()
      expect(asset.key).toBe(`sha256:${pngHash}`)

      const content = contentPath(info.id, asset.id)
      expect(content).toContain("%3A")
      const full = yield* fetchEffect(server, content)
      expect(full.status).toBe(200)
      expect(full.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect(full.headers.get("etag")).toBe(`"${blobID}"`)
      expect(full.headers.get("accept-ranges")).toBe("bytes")
      expect(full.headers.get("content-type")).toBe("image/png")
      expect(full.headers.get("content-disposition")).toBe(
        `attachment; filename="shot.png"; filename*=UTF-8''shot.png`,
      )
      expect(full.headers.get("content-security-policy")).toBe(CSP)
      expect(full.headers.get("referrer-policy")).toBe("no-referrer")
      expect(full.headers.get("x-content-type-options")).toBe("nosniff")
      expect(yield* bytesOf(full)).toEqual(pngBytes)

      // The same bytes at the path with the colons left unencoded.
      const plain = `/api/experimental/session/${info.id}/asset/${asset.id}/content`
      const plainResponse = yield* fetchEffect(server, plain)
      expect(plainResponse.status).toBe(200)
      expect(yield* bytesOf(plainResponse)).toEqual(pngBytes)

      const strong = yield* fetchEffect(server, content, { headers: { "if-none-match": `"${blobID}"` } })
      expect(strong.status).toBe(304)
      expect((yield* bytesOf(strong)).length).toBe(0)
      const weak = yield* fetchEffect(server, content, { headers: { "if-none-match": `W/"${blobID}"` } })
      expect(weak.status).toBe(304)
      expect((yield* bytesOf(weak)).length).toBe(0)
      expect(
        (yield* fetchEffect(server, content, { headers: { "if-none-match": `"other"` } })).status,
      ).toBe(200)

      const size = pngBytes.length
      const partial = yield* fetchEffect(server, content, { headers: { range: "bytes=2-5" } })
      expect(partial.status).toBe(206)
      expect(partial.headers.get("content-range")).toBe(`bytes 2-5/${size}`)
      expect(yield* bytesOf(partial)).toEqual(pngBytes.slice(2, 6))

      const suffix = yield* fetchEffect(server, content, { headers: { range: "bytes=-4" } })
      expect(suffix.status).toBe(206)
      expect(suffix.headers.get("content-range")).toBe(`bytes ${size - 4}-${size - 1}/${size}`)
      expect(yield* bytesOf(suffix)).toEqual(pngBytes.slice(size - 4))

      const unsatisfiable = yield* fetchEffect(server, content, { headers: { range: `bytes=${size}-` } })
      expect(unsatisfiable.status).toBe(416)
      expect(unsatisfiable.headers.get("content-range")).toBe(`bytes */${size}`)
      expect((yield* bytesOf(unsatisfiable)).length).toBe(0)

      const staleRange = yield* fetchEffect(server, content, {
        headers: { range: "bytes=2-5", "if-range": `"other"` },
      })
      expect(staleRange.status).toBe(200)
      expect(staleRange.headers.get("content-range")).toBeNull()
      expect(yield* bytesOf(staleRange)).toEqual(pngBytes)

      const head = yield* fetchEffect(server, content, { method: "HEAD" })
      expect(head.status).toBe(200)
      expect(head.headers.get("content-length")).toBe(String(size))
      expect((yield* bytesOf(head)).length).toBe(0)
      const headRange = yield* fetchEffect(server, content, { method: "HEAD", headers: { range: "bytes=2-5" } })
      expect(headRange.status).toBe(200)
      expect(headRange.headers.get("content-length")).toBe(String(size))
      expect(headRange.headers.get("content-range")).toBeNull()
      expect((yield* bytesOf(headRange)).length).toBe(0)
    })
  }),
)

it.live("serves a live local file without booting its Location and follows an overwrite", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-local-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { session_asset: true } })
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(server.directory, "renders"), { recursive: true })
        await fs.writeFile(path.join(server.directory, "renders", "render.png"), "rendered")
        await fs.writeFile(path.join(server.directory, "photo.png"), "0123456789")
        await fs.writeFile(path.join(server.directory, "picture.svg"), "<svg></svg>")
      })
      const info = yield* seed(server.client, server.directory, [
        { id: "msg_a", type: "user", text: "Look", time: created },
        {
          id: "msg_b",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [
            {
              type: "tool",
              id: "call_write",
              name: "write",
              executed: true,
              state: {
                status: "completed",
                input: { path: "renders/render.png", content: "" },
                content: [{ type: "text", text: "Wrote it" }],
              },
              time: { created: 110, ran: 111, completed: 112 },
            },
            { type: "text", text: "Here is `photo.png` and `picture.svg` for you." },
          ],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const locations = Context.get(server.context, LocationServiceMap.Service)
      const ref = Location.Ref.make({ directory: AbsolutePath.make(server.directory) })
      expect(yield* locations.has(ref)).toBe(false)

      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      expect(listed.data.map((asset) => asset.id)).toEqual([
        "msg_b:written:call_write",
        "msg_b:text:0:0",
        "msg_b:text:0:1",
      ])

      const content = contentPath(info.id, "msg_b:text:0:0")
      const full = yield* fetchEffect(server, content)
      expect(full.status).toBe(200)
      expect(full.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(full.headers.get("accept-ranges")).toBe("bytes")
      expect(full.headers.get("content-type")).toBe("image/png")
      expect(full.headers.get("content-disposition")).toBe(
        `attachment; filename="photo.png"; filename*=UTF-8''photo.png`,
      )
      expect(full.headers.get("content-security-policy")).toBe(CSP)
      const etag = full.headers.get("etag") ?? ""
      expect(etag).toMatch(/^W\/"[0-9a-f]+-[0-9a-f]+"$/)
      expect(full.headers.get("last-modified")).toBeTruthy()
      expect(yield* bytesOf(full)).toEqual(utf8.encode("0123456789"))

      expect((yield* fetchEffect(server, content, { headers: { "if-none-match": etag } })).status).toBe(304)
      const unrelated = yield* fetchEffect(server, content, { headers: { "if-none-match": `"unrelated"` } })
      expect(unrelated.status).toBe(200)
      expect(yield* bytesOf(unrelated)).toEqual(utf8.encode("0123456789"))

      const partial = yield* fetchEffect(server, content, { headers: { range: "bytes=1-3" } })
      expect(partial.status).toBe(206)
      expect(partial.headers.get("content-range")).toBe("bytes 1-3/10")
      expect(yield* bytesOf(partial)).toEqual(utf8.encode("123"))
      const unsatisfiable = yield* fetchEffect(server, content, { headers: { range: "bytes=10-" } })
      expect(unsatisfiable.status).toBe(416)
      expect(unsatisfiable.headers.get("content-range")).toBe("bytes */10")

      const head = yield* fetchEffect(server, content, { method: "HEAD" })
      expect(head.status).toBe(200)
      expect(head.headers.get("content-length")).toBe("10")
      expect((yield* bytesOf(head)).length).toBe(0)

      const written = yield* fetchEffect(server, contentPath(info.id, "msg_b:written:call_write"))
      expect(written.status).toBe(200)
      expect(yield* bytesOf(written)).toEqual(utf8.encode("rendered"))

      const svg = yield* fetchEffect(server, contentPath(info.id, "msg_b:text:0:1"))
      expect(svg.status).toBe(200)
      expect(svg.headers.get("content-type")).toBe("text/plain; charset=utf-8")
      expect(svg.headers.get("content-disposition")).toBe(
        `attachment; filename="picture.svg"; filename*=UTF-8''picture.svg`,
      )
      expect(svg.headers.get("x-content-type-options")).toBe("nosniff")
      expect(yield* bytesOf(svg)).toEqual(utf8.encode("<svg></svg>"))

      // A live file is revalidated, so new bytes get a new weak etag and an old validator serves them again.
      yield* Effect.promise(() => fs.writeFile(path.join(server.directory, "photo.png"), "abcdefghijkl"))
      const changed = yield* fetchEffect(server, content)
      expect(changed.status).toBe(200)
      expect(yield* bytesOf(changed)).toEqual(utf8.encode("abcdefghijkl"))
      const changedEtag = changed.headers.get("etag") ?? ""
      expect(changedEtag).not.toBe(etag)
      const stale = yield* fetchEffect(server, content, { headers: { "if-none-match": etag } })
      expect(stale.status).toBe(200)
      expect(yield* bytesOf(stale)).toEqual(utf8.encode("abcdefghijkl"))

      expect(yield* locations.has(ref)).toBe(false)
    })
  }),
)

it.live("streams a workspace file through a transient read failure, retrying only that chunk", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-workspace-")).path
    yield* Effect.gen(function* () {
      const workspaceID = Environment.ID.make("wrk_asset_test")
      const driver = Environment.makeMemoryDriver()
      const base = Environment.make(workspaceID, driver)
      // Larger than the 256 KiB first chunk, so the failure lands on a read the stream did not start with.
      const content = new Uint8Array(700_000).map((_, index) => index % 251)
      const failing = { once: true }
      const environment: Environment.Interface = {
        ...base,
        files: {
          ...base.files,
          read: (file, range) =>
            Effect.gen(function* () {
              if (failing.once && range !== undefined && range.offset === 256 * 1024 && range.length > 1) {
                failing.once = false
                return yield* new Environment.Failed({ path: file, cause: "offline", transient: true })
              }
              return yield* base.files.read(file, range)
            }),
        },
      }
      const environments = Environments.Service.of({
        get: () => Effect.succeed(environment),
        lookup: () => Effect.succeed(environment),
        has: (id) => Effect.succeed(id === workspaceID),
        availability: () => Effect.succeed({ _tag: "Ready" }),
      })
      yield* environment.files.write("/p/clip.mp4", content)
      const server = yield* start({
        root,
        experimental: { session_asset: true },
        overrides: [Environments.node.replace(Layer.succeed(Environments.Service, environments))],
      })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Rendered `clip.mp4`" }],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      // The session moved to a workspace whose files only the memory environment has.
      const database = new Sqlite(server.database)
      database.run("UPDATE session_v2 SET directory = ?, workspace_id = ? WHERE id = ?", [
        "/p",
        workspaceID,
        info.id,
      ])
      database.close()
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:text:0:0")
      expect(asset.path).toBe("/p/clip.mp4")
      expect(asset.environmentID).toBe(workspaceID)

      const contentURL = contentPath(info.id, asset.id)
      const full = yield* fetchEffect(server, contentURL)
      expect(full.status).toBe(200)
      expect(full.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(yield* bytesOf(full)).toEqual(content)
      expect(failing.once).toBe(false)

      const partial = yield* fetchEffect(server, contentURL, { headers: { range: "bytes=100-105" } })
      expect(partial.status).toBe(206)
      expect(partial.headers.get("content-range")).toBe("bytes 100-105/700000")
      expect(yield* bytesOf(partial)).toEqual(content.slice(100, 106))
    })
  }),
)

it.live("serves inline bytes, a legacy blob row and an unlinked blob_v2 row immutably", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-fallback-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { session_asset: true } })
      const legacyBytes = utf8.encode("legacy blob bytes")
      const legacyHash = sha(legacyBytes)
      const unlinkedBytes = utf8.encode("unlinked blob bytes")
      const unlinkedHash = sha(unlinkedBytes)
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: png, mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
        {
          id: "msg_b",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [
            {
              type: "tool",
              id: "call_read",
              name: "read",
              executed: true,
              state: {
                status: "completed",
                input: {},
                content: [{ type: "file", uri: `data:image/gif;base64,${gif}`, mime: "image/gif" }],
              },
              time: { created: 110, ran: 111, completed: 112 },
            },
          ],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
        {
          id: "msg_c",
          type: "user",
          text: "Legacy",
          files: [
            {
              data: Buffer.from(legacyBytes).toString("base64"),
              mime: "image/gif",
              source: inline,
              name: "legacy.gif",
            },
          ],
          time: { created: 130 },
        },
        {
          id: "msg_d",
          type: "user",
          text: "Remote",
          files: [
            {
              data: Buffer.from(unlinkedBytes).toString("base64"),
              mime: "image/png",
              source: inline,
              name: "remote.png",
            },
          ],
          time: { created: 140 },
        },
      ])
      // The messages keep no inline bytes, only "media:" refs, as rows written before the blob store did.
      const database = new Sqlite(server.database)
      const rewrite = (messageID: string, hash: string, mime: string, name: string) => {
        const row = database.query("SELECT data FROM session_message WHERE id = ?").get(messageID) as
          | { data: string }
          | null
        if (row === null) throw new Error(`Missing message ${messageID}`)
        const data = JSON.parse(row.data) as { files: Array<Record<string, unknown>> }
        data.files[0] = { uri: `media:${hash}`, mime, source: inline, name }
        database.run("UPDATE session_message SET data = ? WHERE id = ?", [JSON.stringify(data), messageID])
      }
      rewrite("msg_c", legacyHash, "image/gif", "legacy.gif")
      // A pre-blob-store row: only "blob" holds the bytes, linked to the message by "blob_ref".
      database.run("INSERT INTO blob (hash, mime, bytes, data, time_created) VALUES (?, ?, ?, ?, ?)", [
        legacyHash,
        "image/gif",
        legacyBytes.length,
        Buffer.from(legacyBytes),
        Date.now(),
      ])
      database.run("INSERT INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, ?, ?, ?)", [
        info.id,
        "msg_c",
        legacyHash,
        3,
      ])
      database.close()

      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const inlineFile = findAsset(listed, "msg_a:file:0")
      const inlineTool = findAsset(listed, "msg_b:tool:call_read:0")
      const legacy = findAsset(listed, "msg_c:file:0")
      const unlinked = findAsset(listed, "msg_d:file:0")
      for (const asset of [inlineFile, inlineTool, legacy, unlinked]) {
        expect(asset.blobID).toBeUndefined()
        expect(asset.path).toBeUndefined()
      }
      expect(inlineFile.key).toBe(`sha256:${pngHash}`)
      expect(inlineTool.key).toBe(`sha256:${sha(gifBytes)}`)
      expect(legacy.key).toBe(`sha256:${legacyHash}`)
      expect(unlinked.key).toBe(`sha256:${unlinkedHash}`)

      const full = yield* fetchEffect(server, contentPath(info.id, inlineFile.id))
      expect(full.status).toBe(200)
      expect(full.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect(full.headers.get("etag")).toBe(`"${pngHash}"`)
      expect(full.headers.get("accept-ranges")).toBe("bytes")
      expect(full.headers.get("content-security-policy")).toBe(CSP)
      expect(full.headers.get("referrer-policy")).toBe("no-referrer")
      expect(full.headers.get("x-content-type-options")).toBe("nosniff")
      expect(yield* bytesOf(full)).toEqual(pngBytes)

      const tool = yield* fetchEffect(server, contentPath(info.id, inlineTool.id))
      expect(tool.status).toBe(200)
      expect(yield* bytesOf(tool)).toEqual(gifBytes)

      expect(
        (yield* fetchEffect(server, contentPath(info.id, inlineFile.id), {
          headers: { "if-none-match": `"${pngHash}"` },
        })).status,
      ).toBe(304)
      const partial = yield* fetchEffect(server, contentPath(info.id, inlineFile.id), {
        headers: { range: "bytes=2-5" },
      })
      expect(partial.status).toBe(206)
      expect(partial.headers.get("content-range")).toBe(`bytes 2-5/${pngBytes.length}`)
      const unsatisfiable = yield* fetchEffect(server, contentPath(info.id, inlineFile.id), {
        headers: { range: `bytes=${pngBytes.length}-` },
      })
      expect(unsatisfiable.status).toBe(416)
      expect(unsatisfiable.headers.get("content-range")).toBe(`bytes */${pngBytes.length}`)

      // The legacy row's bytes, read from "blob" because the message holds only a ref.
      const legacyResponse = yield* fetchEffect(server, contentPath(info.id, legacy.id))
      expect(legacyResponse.status).toBe(200)
      expect(legacyResponse.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect(legacyResponse.headers.get("etag")).toBe(`"${legacyHash}"`)
      expect(yield* bytesOf(legacyResponse)).toEqual(legacyBytes)

      // Stored after indexing, with no blob_ref_v2 row and no blob_id on the asset: findBlob still serves it.
      const blobs = Context.get(server.context, BlobStore.Service)
      yield* blobs.write(Stream.make(unlinkedBytes), { mime: "image/png" })
      const unlinkedResponse = yield* fetchEffect(server, contentPath(info.id, unlinked.id))
      expect(unlinkedResponse.status).toBe(200)
      expect(unlinkedResponse.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect(unlinkedResponse.headers.get("etag")).toMatch(/^"blob_/)
      expect(yield* bytesOf(unlinkedResponse)).toEqual(unlinkedBytes)
    })
  }),
)

it.live("hides content a revert removes and fails cleanly for missing rows and a disabled flag", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-errors-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { session_asset: true } })
      const staged = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: png, mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
      ])
      const content = contentPath(staged.id, "msg_a:file:0")
      expect((yield* fetchEffect(server, content)).status).toBe(200)

      const database = new Sqlite(server.database)
      // A staged revert at the first message hides it and everything after it.
      database.run("UPDATE session_v2 SET revert = ? WHERE id = ?", [
        JSON.stringify({ messageID: "msg_a" }),
        staged.id,
      ])
      database.close()
      const hidden = yield* fetchEffect(server, content)
      expect(hidden.status).toBe(404)
      expect(yield* jsonOf(hidden)).toMatchObject({ _tag: "AssetNotFoundError" })

      const missingAsset = yield* fetchEffect(server, contentPath(staged.id, "msg_a:file:9"))
      expect(missingAsset.status).toBe(404)
      expect(yield* jsonOf(missingAsset)).toMatchObject({ _tag: "AssetNotFoundError" })
      const missingSession = yield* fetchEffect(server, contentPath(Session.ID.create(), "msg_a:file:0"))
      expect(missingSession.status).toBe(404)
      expect(yield* jsonOf(missingSession)).toMatchObject({ _tag: "SessionNotFoundError" })

      const committed = yield* seed(server.client, server.directory, [
        {
          id: "msg_b",
          type: "user",
          text: "Look",
          files: [{ data: gif, mime: "image/gif", source: inline, name: "clip.gif" }],
          time: created,
        },
      ])
      yield* Effect.promise(() =>
        server.client.session.revert.stage({ sessionID: committed.id, messageID: "msg_b", files: false }),
      )
      yield* Effect.promise(() => server.client.session.revert.commit({ sessionID: committed.id }))
      // The committed revert deletes the boundary message and after it.
      const checks = new Sqlite(server.database)
      const deadline = Date.now() + 10_000
      while (Date.now() < deadline) {
        const row = checks.query("SELECT count(*) AS count FROM session_message WHERE session_id = ?").get(
          committed.id,
        ) as { count: number }
        if (row.count === 0) break
        yield* Effect.promise(() => new Promise((resolve) => setTimeout(resolve, 20)))
      }
      checks.close()
      const gone = yield* fetchEffect(server, contentPath(committed.id, "msg_b:file:0"))
      expect(gone.status).toBe(404)
      expect(yield* jsonOf(gone)).toMatchObject({ _tag: "AssetNotFoundError" })

      yield* Effect.promise(() => fs.mkdir(path.join(root, "disabled"), { recursive: true }))
      const disabled = yield* start({ root: path.join(root, "disabled"), experimental: { session_asset: false } })
      const ticket = yield* fetchEffect(disabled, ticketPath(Session.ID.create()), { method: "POST" })
      expect(ticket.status).toBe(503)
      expect(yield* jsonOf(ticket)).toMatchObject({ _tag: "ServiceUnavailableError" })
      const off = yield* fetchEffect(disabled, contentPath(Session.ID.create(), "msg_a:file:0"))
      expect(off.status).toBe(503)
      expect(yield* jsonOf(off)).toMatchObject({ _tag: "ServiceUnavailableError" })
    })
  }),
)

it.live("issues session-scoped read-only tickets that authenticate only that session's content", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-tickets-")).path
    yield* Effect.gen(function* () {
      yield* Effect.promise(() => fs.mkdir(path.join(root, "open"), { recursive: true }))
      const open = yield* start({ root: path.join(root, "open"), experimental: { session_asset: true } })
      const anonymous = yield* seed(open.client, open.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: png, mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
      ])
      const noTicket = yield* fetchEffect(open, ticketPath(anonymous.id), { method: "POST" })
      expect(noTicket.status).toBe(200)
      expect(yield* jsonOf(noTicket)).toEqual({ data: {} })
      expect((yield* fetchEffect(open, contentPath(anonymous.id, "msg_a:file:0"))).status).toBe(200)

      yield* Effect.promise(() => fs.mkdir(path.join(root, "locked"), { recursive: true }))
      const server = yield* start({
        root: path.join(root, "locked"),
        password: "secret",
        experimental: { session_asset: true },
      })
      const first = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: png, mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
      ])
      const second = yield* seed(server.client, server.directory, [
        {
          id: "msg_b",
          type: "user",
          text: "Look",
          files: [{ data: gif, mime: "image/gif", source: inline, name: "clip.gif" }],
          time: created,
        },
      ])
      const authorization = `Basic ${btoa("opencode:secret")}`
      const denied = yield* fetchEffect(server, ticketPath(first.id), { method: "POST" })
      expect(denied.status).toBe(401)
      const before = Date.now()
      const issuedResponse = yield* fetchEffect(server, ticketPath(first.id), {
        method: "POST",
        headers: { authorization },
      })
      expect(issuedResponse.status).toBe(200)
      const issued = (yield* jsonOf(issuedResponse)) as { data: { ticket?: string; expires?: number } }
      const ticket = issued.data.ticket ?? ""
      expect(ticket.length).toBeGreaterThan(0)
      expect(issued.data.expires ?? 0).toBeGreaterThan(
        before + (ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS - 5) * 1000,
      )
      expect(issued.data.expires ?? 0).toBeLessThanOrEqual(
        Date.now() + ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS * 1000,
      )

      const firstContent = contentPath(first.id, "msg_a:file:0")
      const ticketed = yield* fetchEffect(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`)
      expect(ticketed.status).toBe(200)
      expect(yield* bytesOf(ticketed)).toEqual(pngBytes)
      const ticketedHead = yield* fetchEffect(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`, {
        method: "HEAD",
      })
      expect(ticketedHead.status).toBe(200)
      expect(ticketedHead.headers.get("content-length")).toBe(String(pngBytes.length))
      expect((yield* bytesOf(ticketedHead)).length).toBe(0)
      const ticketedRange = yield* fetchEffect(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`, {
        headers: { range: "bytes=1-3" },
      })
      expect(ticketedRange.status).toBe(206)
      expect(yield* bytesOf(ticketedRange)).toEqual(pngBytes.slice(1, 4))

      const config = { password: Option.some("secret"), username: "opencode" }
      const expired =
        ServerAuth.issueSessionAssetTicket(
          config,
          first.id,
          Date.now() - 2 * ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS * 1000,
        )?.ticket ?? ""
      const rotated = ServerAuth.issueSessionAssetTicket({ ...config, password: Option.some("old") }, first.id)?.ticket ?? ""
      const fileTicket = ServerAuth.issueFileTicket(config, "gpu:~/clip.mp4")?.ticket ?? ""
      const rejected = [
        `${contentPath(second.id, "msg_b:file:0")}?ticket=${encodeURIComponent(ticket)}`,
        `${firstContent}?ticket=${encodeURIComponent(expired)}`,
        `${firstContent}?ticket=${encodeURIComponent(`${ticket}x`)}`,
        `${firstContent}?ticket=${encodeURIComponent(fileTicket)}`,
        `${firstContent}?ticket=${encodeURIComponent(rotated)}`,
        `${firstContent}?ticket=bad&ticket=${encodeURIComponent(ticket)}`,
        `${firstContent}?ticket=`,
      ]
      for (const target of rejected) {
        const response = yield* fetchEffect(server, target)
        expect(response.status).toBe(401)
        expect(yield* jsonOf(response)).toMatchObject({ _tag: "UnauthorizedError" })
      }
      const asPassword = yield* fetchEffect(server, firstContent, {
        headers: { authorization: `Basic ${btoa(`opencode:${ticket}`)}` },
      })
      expect(asPassword.status).toBe(401)
      const listRoute = yield* fetchEffect(
        server,
        `/api/experimental/session/${encodeURIComponent(first.id)}/asset?ticket=${encodeURIComponent(ticket)}`,
      )
      expect(listRoute.status).toBe(401)
      const sessionRoute = yield* fetchEffect(
        server,
        `/api/session/${encodeURIComponent(first.id)}?ticket=${encodeURIComponent(ticket)}`,
      )
      expect(sessionRoute.status).toBe(401)

      expect(UrlParams.redactUrl(`${BASE}${firstContent}?ticket=abc`, REDACTED_URL_PARAMS)).toBe(
        `${BASE}${firstContent}?ticket=REDACTED`,
      )
    })
  }),
)

it.live("serves blob-backed and on-disk PDF documents with validators and session tickets", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-document-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({
        root,
        password: "secret",
        experimental: { media_blob: true, session_asset: true },
      })
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(server.directory, "reports"), { recursive: true })
        await fs.writeFile(path.join(server.directory, "reports", "report.pdf"), pdfBytes)
      })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Summarize this",
          files: [{ data: pdf, mime: "application/pdf", source: inline, name: "quarterly.pdf" }],
          time: created,
        },
        {
          id: "msg_b",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [
            {
              type: "tool",
              id: "call_read",
              name: "read",
              executed: true,
              state: {
                status: "completed",
                input: { path: "reports/report.pdf" },
                content: [{ type: "text", text: "Extracted the report" }],
              },
              time: { created: 110, ran: 111, completed: 112 },
            },
          ],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const listed = yield* Effect.promise(() =>
        server.client.experimental.session.asset({ sessionID: info.id, counts: true }),
      )
      const blobPDF = findAsset(listed, "msg_a:file:0")
      const pathPDF = findAsset(listed, "msg_b:read:call_read")
      expect(blobPDF.type).toBe("document")
      expect(pathPDF.type).toBe("document")
      expect(blobPDF.blobID).toMatch(/^blob_/)
      expect(blobPDF.path).toBeUndefined()
      expect(pathPDF.path).toBe(path.join(server.directory, "reports", "report.pdf"))
      expect(pathPDF.blobID).toBeUndefined()
      expect(listed.counts?.document ?? 0).toBeGreaterThanOrEqual(2)

      const authorization = `Basic ${btoa("opencode:secret")}`
      const blobContent = contentPath(info.id, blobPDF.id)
      const pathContent = contentPath(info.id, pathPDF.id)

      const blob = yield* fetchEffect(server, blobContent, { headers: { authorization } })
      expect(blob.status).toBe(200)
      expect(blob.headers.get("content-type")).toBe("application/pdf")
      expect(blob.headers.get("content-disposition")).toBe(
        `attachment; filename="quarterly.pdf"; filename*=UTF-8''quarterly.pdf`,
      )
      expect(blob.headers.get("x-content-type-options")).toBe("nosniff")
      expect(blob.headers.get("content-security-policy")).toBe(CSP)
      expect(blob.headers.get("referrer-policy")).toBe("no-referrer")
      expect(blob.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect(blob.headers.get("etag")).toBe(`"${blobPDF.blobID}"`)
      expect(yield* bytesOf(blob)).toEqual(pdfBytes)

      const pathResponse = yield* fetchEffect(server, pathContent, { headers: { authorization } })
      expect(pathResponse.status).toBe(200)
      expect(pathResponse.headers.get("content-type")).toBe("application/pdf")
      expect(pathResponse.headers.get("content-disposition")).toBe(
        `attachment; filename="report.pdf"; filename*=UTF-8''report.pdf`,
      )
      expect(pathResponse.headers.get("x-content-type-options")).toBe("nosniff")
      expect(pathResponse.headers.get("content-security-policy")).toBe(CSP)
      expect(pathResponse.headers.get("referrer-policy")).toBe("no-referrer")
      expect(pathResponse.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      const pathETag = pathResponse.headers.get("etag") ?? ""
      expect(pathETag).toMatch(/^W\/"[0-9a-f]+-[0-9a-f]+"$/)
      expect(pathResponse.headers.get("last-modified")).toBeTruthy()
      expect(yield* bytesOf(pathResponse)).toEqual(pdfBytes)

      const blobRange = yield* fetchEffect(server, blobContent, {
        headers: { authorization, range: "bytes=0-7" },
      })
      expect(blobRange.status).toBe(206)
      expect(blobRange.headers.get("content-range")).toBe(`bytes 0-7/${pdfBytes.length}`)
      expect(yield* bytesOf(blobRange)).toEqual(pdfBytes.slice(0, 8))

      const pathRange = yield* fetchEffect(server, pathContent, {
        headers: { authorization, range: "bytes=0-7" },
      })
      expect(pathRange.status).toBe(206)
      expect(pathRange.headers.get("content-range")).toBe(`bytes 0-7/${pdfBytes.length}`)
      expect(yield* bytesOf(pathRange)).toEqual(pdfBytes.slice(0, 8))

      const blobCached = yield* fetchEffect(server, blobContent, {
        headers: { authorization, "if-none-match": `"${blobPDF.blobID}"` },
      })
      expect(blobCached.status).toBe(304)
      expect(blobCached.headers.get("etag")).toBe(`"${blobPDF.blobID}"`)
      expect(blobCached.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
      expect((yield* bytesOf(blobCached)).length).toBe(0)

      const pathCached = yield* fetchEffect(server, pathContent, {
        headers: { authorization, "if-none-match": pathETag },
      })
      expect(pathCached.status).toBe(304)
      expect(pathCached.headers.get("etag")).toBe(pathETag)
      expect(pathCached.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(pathCached.headers.get("last-modified")).toBeTruthy()
      expect((yield* bytesOf(pathCached)).length).toBe(0)

      const issuedResponse = yield* fetchEffect(server, ticketPath(info.id), {
        method: "POST",
        headers: { authorization },
      })
      expect(issuedResponse.status).toBe(200)
      const issued = (yield* jsonOf(issuedResponse)) as { data: { ticket?: string } }
      const ticket = issued.data.ticket ?? ""
      expect(ticket.length).toBeGreaterThan(0)
      const blobTicketed = yield* fetchEffect(server, `${blobContent}?ticket=${encodeURIComponent(ticket)}`)
      expect(blobTicketed.status).toBe(200)
      expect(yield* bytesOf(blobTicketed)).toEqual(pdfBytes)
      const pathTicketed = yield* fetchEffect(server, `${pathContent}?ticket=${encodeURIComponent(ticket)}`)
      expect(pathTicketed.status).toBe(200)
      expect(yield* bytesOf(pathTicketed)).toEqual(pdfBytes)

      const other = yield* seed(server.client, server.directory, [
        { id: "msg_other", type: "user", text: "Nothing here", time: created },
      ])
      const otherTicketResponse = yield* fetchEffect(server, ticketPath(other.id), {
        method: "POST",
        headers: { authorization },
      })
      expect(otherTicketResponse.status).toBe(200)
      const otherTicket = ((yield* jsonOf(otherTicketResponse)) as { data: { ticket?: string } }).data.ticket ?? ""
      const wrongSession = yield* fetchEffect(server, `${blobContent}?ticket=${encodeURIComponent(otherTicket)}`)
      expect(wrongSession.status).toBe(401)
      expect(yield* jsonOf(wrongSession)).toMatchObject({ _tag: "UnauthorizedError" })
    })
  }),
)

it.live("rejects ticketed content smuggled through raw HTTP paths", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-raw-")).path
    const server = yield* ServerProcess.start<never, never>({
      hostname: "127.0.0.1",
      port: 0,
      password: "secret",
      app: { version: "test" },
      database: { path: ":memory:" },
      config: {
        directory: root,
        project: false,
        content: JSON.stringify({ experimental: { session_asset: true } }),
      },
      models: { fetch: false },
      fs: { filewatcher: false },
    })
    const port = Number(new URL(HttpServer.formatAddress(server.address)).port)
    const target = `/api/experimental/session/${Session.ID.create()}/asset/msg_a%3Afile%3A0/content`
    expect(yield* Effect.promise(() => rawHttpStatus(port, `${target};ticket=abc`))).toBe(401)
    expect(yield* Effect.promise(() => rawHttpStatus(port, `/x/%2e%2e${target}?ticket=abc`))).toBe(401)
    expect(yield* Effect.promise(() => rawHttpStatus(port, `${target}?ticket=abc`))).toBe(401)
  }),
)

function rawHttpStatus(port: number, rawTarget: string, extraHeaders = "") {
  return new Promise<number>((resolve, reject) => {
    const socket = createConnection({ host: "127.0.0.1", port })
    let data = ""
    socket.on("connect", () => {
      socket.write(`GET ${rawTarget} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\n${extraHeaders}Connection: close\r\n\r\n`)
    })
    socket.on("data", (chunk) => {
      data += chunk.toString("utf8")
    })
    socket.on("end", () => {
      const match = /^HTTP\/1\.1 (\d{3})/.exec(data)
      if (!match) return reject(new Error(`Unexpected HTTP response: ${JSON.stringify(data.slice(0, 200))}`))
      resolve(Number(match[1]))
    })
    socket.on("error", reject)
  })
}