import { Database } from "bun:sqlite"
import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import { createConnection } from "node:net"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { expect } from "bun:test"
import { OpenCode, type SessionMessageInfo, type SessionMessageToolStateCompleted } from "@opencode/client"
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
import { ContentHeaders } from "../src/content-headers"
import { ServerProcess } from "../src/process"
import { REDACTED_URL_PARAMS } from "../src/request-tracing"
import { serveRoutes } from "./fixture/routes"

// A one-pixel PNG and GIF, real images so the blob store sniffs the types it serves.
const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const gif = "R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="
// A minimal PDF: catalog, one page, a content stream and its font.
const pdf = "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCAzMDAgMzAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA0NyA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDQwIDI1MCBUZCAoUXVhcnRlcmx5IHJlcG9ydCkgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzMzggMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MDgKJSVFT0YK"
const pngBytes = new Uint8Array(Buffer.from(png, "base64"))
const gifBytes = new Uint8Array(Buffer.from(gif, "base64"))
const pdfBytes = new Uint8Array(Buffer.from(pdf, "base64"))
const utf8 = new TextEncoder()
const created = { created: 100 }
const inline = { type: "inline" } as const
const BASE = "http://opencode.local"
const sha = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")
const pngHash = sha(pngBytes)
const basic = (password: string) => `Basic ${btoa(`opencode:${password}`)}`

type ServerLike = { readonly fetch: (input: string | URL, init?: RequestInit) => Promise<Response> }
type UserFile = NonNullable<Extract<SessionMessageInfo, { type: "user" }>["files"]>[number]
type AssistantContent = Extract<SessionMessageInfo, { type: "assistant" }>["content"]

const fetchEffect = (server: ServerLike, target: string, init?: RequestInit) => Effect.promise(() => server.fetch(`${BASE}${target}`, init))
const bytesOf = (response: Response) => Effect.promise(async () => new Uint8Array(await response.arrayBuffer()))
const jsonOf = (response: Response) => Effect.promise(() => response.json() as Promise<unknown>)
const contentPath = (sessionID: string, assetID: string) => `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/${encodeURIComponent(assetID)}/content`
const ticketRequest = (server: ServerLike, sessionID: string, assetIDs: ReadonlyArray<string>, headers?: Record<string, string>) =>
  fetchEffect(server, `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/ticket`, {
    method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify({ assetIDs }),
  })
const makeClient = (handler: (input: string | URL, init?: RequestInit) => Promise<Response>, headers?: Record<string, string>) =>
  OpenCode.make({
    baseUrl: BASE, headers,
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(input instanceof Request ? input.url : input, init), { preconnect: fetch.preconnect }),
  })
const makeServer = Effect.fnUntraced(function* (
  root: string,
  database: string,
  options: { readonly experimental?: Record<string, boolean>; readonly password?: string; readonly overrides?: Replacements } = {},
) {
  const server = yield* serveRoutes(
    {
      app: { version: "test" }, database: { path: database },
      ...(options.password === undefined ? {} : { password: options.password }),
      config: { directory: root, project: false, content: JSON.stringify({ experimental: options.experimental ?? { session_asset: true } }) },
      models: { fetch: false }, fs: { filewatcher: false },
    },
    [Global.node.replace(tempGlobalLayer), ...(options.overrides ?? [])],
  )
  return {
    ...server, directory: path.join(root, "project"), database,
    client: makeClient(server.fetch, options.password === undefined ? undefined : { authorization: basic(options.password) }),
  }
})
const seed = (client: ReturnType<typeof OpenCode.make>, directory: string, messages: SessionMessageInfo[]) =>
  Effect.promise(async () => {
    await fs.mkdir(directory, { recursive: true })
    const sessionID = Session.ID.create()
    const template = await client.session.create({ title: "Assets", location: { directory } })
    return client.experimental.session.import({ info: { ...template, id: sessionID }, location: { directory }, messages })
  })
const assetsOf = (client: ReturnType<typeof OpenCode.make>, sessionID: string) =>
  Effect.promise(() => client.experimental.session.asset({ sessionID }))
const assetOf = Effect.fnUntraced(function* (client: ReturnType<typeof OpenCode.make>, sessionID: string, assetID: string) {
  const listed = yield* assetsOf(client, sessionID)
  const found = listed.data.find((asset) => asset.id === assetID)
  if (found === undefined) throw new Error(`Missing asset ${assetID}`)
  return found
})
const expectError = Effect.fnUntraced(function* (response: Response, status: number, tag: string) {
  expect(response.status).toBe(status)
  expect(yield* jsonOf(response)).toMatchObject({ _tag: tag })
})
const expectStatus = Effect.fnUntraced(function* (server: ServerLike, target: string, status: number, init?: RequestInit) {
  const response = yield* fetchEffect(server, target, init)
  expect(response.status).toBe(status)
  return response
})
const expectRange = Effect.fnUntraced(function* (server: ServerLike, target: string, range: string, status: number, contentRange: string) {
  const response = yield* fetchEffect(server, target, { headers: { range } })
  expect([response.status, response.headers.get("content-range")]).toEqual([status, contentRange])
  return response
})
const expectDownload = (response: Response, name: string, mime: string) => {
  for (const entry of Object.entries(ContentHeaders.download({ path: name, mime }))) expect(response.headers.get(entry[0])).toBe(entry[1])
}
const file = (data: string, mime: string, name: string, source: UserFile["source"] = inline): UserFile => ({ data, mime, source, name })
const user = (id: string, files: UserFile[] = [], text = "Look"): SessionMessageInfo => ({ id, type: "user", text, time: created, files })
const tool = (id: string, name: string, input: SessionMessageToolStateCompleted["input"], content: SessionMessageToolStateCompleted["content"]) => ({
  type: "tool" as const, id, name, executed: true,
  state: { status: "completed" as const, input, content }, time: { created: 110, ran: 111, completed: 112 },
})
const assistant = (id: string, content: AssistantContent): SessionMessageInfo => ({
  id, type: "assistant", agent: "build", model: { providerID: "test", id: "test" },
  content, finish: "stop", time: { created: 110, completed: 120 },
})

it.live("serves blob-backed content with immutable validators, ranges and HEAD", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-blob-")).path
    yield* Effect.gen(function* () {
      const server = yield* makeServer(root, path.join(root, "opencode.db"), { experimental: { media_blob: true, session_asset: true } })
      const info = yield* seed(server.client, server.directory, [user("msg_a", [file(png, "image/png", "shot.png")])])
      const asset = yield* assetOf(server.client, info.id, "msg_a:file:0")
      const blobID = asset.blobID ?? ""
      expect(blobID).toMatch(/^blob_/)
      expect([asset.path, asset.key]).toEqual([undefined, `sha256:${pngHash}`])
      const content = contentPath(info.id, asset.id)
      expect(content).toContain("%3A")
      const full = yield* expectStatus(server, content, 200)
      expectDownload(full, "shot.png", "image/png")
      expect([full.headers.get("cache-control"), full.headers.get("etag"), full.headers.get("accept-ranges")]).toEqual(["private, max-age=31536000, immutable", `"${blobID}"`, "bytes"])
      expect(yield* bytesOf(full)).toEqual(pngBytes)
      for (const etag of [`"${blobID}"`, `W/"${blobID}"`]) {
        expect((yield* bytesOf(yield* expectStatus(server, content, 304, { headers: { "if-none-match": etag } }))).length).toBe(0)
      }
      const size = pngBytes.length
      expect(yield* bytesOf(yield* expectRange(server, content, "bytes=2-5", 206, `bytes 2-5/${size}`))).toEqual(pngBytes.slice(2, 6))
      yield* expectRange(server, content, "bytes=-4", 206, `bytes ${size - 4}-${size - 1}/${size}`)
      yield* expectRange(server, content, `bytes=${size}-`, 416, `bytes */${size}`)
      const stale = yield* fetchEffect(server, content, { headers: { range: "bytes=2-5", "if-range": `"other"` } })
      expect([stale.status, stale.headers.get("content-range")]).toEqual([200, null])
      expect(yield* bytesOf(stale)).toEqual(pngBytes)
      const head = yield* fetchEffect(server, content, { method: "HEAD" })
      expect([head.status, head.headers.get("content-length"), (yield* bytesOf(head)).length]).toEqual([200, String(size), 0])
      const headRange = yield* fetchEffect(server, content, { method: "HEAD", headers: { range: "bytes=2-5" } })
      expect([headRange.status, headRange.headers.get("content-length"), headRange.headers.get("content-range"), (yield* bytesOf(headRange)).length]).toEqual([200, String(size), null, 0])
    })
  }),
)

it.live("serves live local files, PDF documents and blob fallback with revalidation", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-local-")).path
    yield* Effect.gen(function* () {
      const server = yield* makeServer(root, path.join(root, "opencode.db"), { experimental: { media_blob: true, session_asset: true } })
      const photo = path.join(server.directory, "photo.png")
      const live = path.join(server.directory, "live.png")
      const report = path.join(server.directory, "reports", "report.pdf")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(server.directory, "renders"), { recursive: true })
        await fs.mkdir(path.dirname(report), { recursive: true })
        await fs.writeFile(path.join(server.directory, "renders", "render.png"), "rendered")
        await fs.writeFile(photo, "0123456789")
        await fs.writeFile(path.join(server.directory, "picture.svg"), "<svg></svg>")
        await fs.writeFile(live, pngBytes)
        await fs.writeFile(report, pdfBytes)
      })
      const info = yield* seed(server.client, server.directory, [
        user("msg_a"),
        assistant("msg_b", [
          tool("call_write", "write", { path: "renders/render.png", content: "" }, [{ type: "text", text: "Wrote it" }]),
          { type: "text", text: "Here is `photo.png` and `picture.svg` for you." },
        ]),
      ])
      const locations = Context.get(server.context, LocationServiceMap.Service)
      const ref = Location.Ref.make({ directory: AbsolutePath.make(server.directory) })
      expect(yield* locations.has(ref)).toBe(false)
      const content = contentPath(info.id, "msg_b:text:0:0")
      const full = yield* expectStatus(server, content, 200)
      expectDownload(full, "photo.png", "image/png")
      expect([full.headers.get("cache-control"), full.headers.get("accept-ranges")]).toEqual(["private, no-cache, no-transform", "bytes"])
      const etag = full.headers.get("etag") ?? ""
      expect(etag).toMatch(/^W\/"[0-9a-f]+-[0-9a-f]+"$/)
      expect(full.headers.get("last-modified")).toBeTruthy()
      expect(yield* bytesOf(full)).toEqual(utf8.encode("0123456789"))
      yield* expectStatus(server, content, 304, { headers: { "if-none-match": etag } })
      expect(yield* bytesOf(yield* expectRange(server, content, "bytes=1-3", 206, "bytes 1-3/10"))).toEqual(utf8.encode("123"))
      const svg = yield* expectStatus(server, contentPath(info.id, "msg_b:text:0:1"), 200)
      expectDownload(svg, "picture.svg", "image/svg+xml")
      expect(yield* bytesOf(svg)).toEqual(utf8.encode("<svg></svg>"))
      // A live file is revalidated: new bytes change the weak etag and an old validator serves them again.
      yield* Effect.promise(() => fs.writeFile(photo, "abcdefghijkl"))
      const changed = yield* expectStatus(server, content, 200)
      expect(yield* bytesOf(changed)).toEqual(utf8.encode("abcdefghijkl"))
      expect(changed.headers.get("etag")).not.toBe(etag)
      expect(yield* bytesOf(yield* expectStatus(server, content, 200, { headers: { "if-none-match": etag } }))).toEqual(utf8.encode("abcdefghijkl"))
      expect(yield* locations.has(ref)).toBe(false)
      // When the live file disappears the blob keeps serving the shown bytes, revalidated and never immutable.
      const fallback = yield* seed(server.client, server.directory, [
        user("msg_live", [file(png, "image/png", "live.png", { type: "uri", uri: pathToFileURL(live).href })]),
      ])
      const liveAsset = yield* assetOf(server.client, fallback.id, "msg_live:file:0")
      const blobID = liveAsset.blobID ?? ""
      expect(blobID).toMatch(/^blob_/)
      expect([liveAsset.path, liveAsset.environmentID, liveAsset.key]).toEqual([live, "local", `file:local:${live}`])
      yield* Effect.promise(() => fs.unlink(live))
      const gone = yield* expectStatus(server, contentPath(fallback.id, liveAsset.id), 200)
      expect(gone.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(gone.headers.get("cache-control")).not.toContain("immutable")
      expect(gone.headers.get("etag")).toBe(`W/"${blobID}"`)
      expect(yield* bytesOf(gone)).toEqual(pngBytes)
      // Blob-backed and on-disk PDF documents share the same validators and range behavior.
      const pdfInfo = yield* seed(server.client, server.directory, [
        user("msg_pdf_a", [file(pdf, "application/pdf", "quarterly.pdf")], "Summarize this"),
        assistant("msg_pdf_b", [
          tool("call_read", "read", { path: "reports/report.pdf" }, [{ type: "text", text: "Extracted the report" }]),
        ]),
      ])
      const blobPDF = yield* assetOf(server.client, pdfInfo.id, "msg_pdf_a:file:0")
      const pathPDF = yield* assetOf(server.client, pdfInfo.id, "msg_pdf_b:read:call_read")
      expect([blobPDF.type, pathPDF.type, pathPDF.path, pathPDF.blobID]).toEqual(["document", "document", report, undefined])
      expect(blobPDF.blobID).toMatch(/^blob_/)
      const blobContent = contentPath(pdfInfo.id, blobPDF.id)
      const pathContent = contentPath(pdfInfo.id, pathPDF.id)
      const blob = yield* expectStatus(server, blobContent, 200)
      expectDownload(blob, "quarterly.pdf", "application/pdf")
      expect([blob.headers.get("cache-control"), blob.headers.get("etag")]).toEqual(["private, max-age=31536000, immutable", `"${blobPDF.blobID}"`])
      expect(yield* bytesOf(blob)).toEqual(pdfBytes)
      const pathResponse = yield* expectStatus(server, pathContent, 200)
      expectDownload(pathResponse, "report.pdf", "application/pdf")
      expect(pathResponse.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      const pathETag = pathResponse.headers.get("etag") ?? ""
      expect(pathETag).toMatch(/^W\/"[0-9a-f]+-[0-9a-f]+"$/)
      expect(pathResponse.headers.get("last-modified")).toBeTruthy()
      expect(yield* bytesOf(pathResponse)).toEqual(pdfBytes)
      for (const contentURL of [blobContent, pathContent]) {
        expect(yield* bytesOf(yield* expectRange(server, contentURL, "bytes=0-7", 206, `bytes 0-7/${pdfBytes.length}`))).toEqual(pdfBytes.slice(0, 8))
        const expectedETag = contentURL === blobContent ? `"${blobPDF.blobID}"` : pathETag
        const cached = yield* expectStatus(server, contentURL, 304, { headers: { "if-none-match": expectedETag } })
        expect([cached.headers.get("etag"), (yield* bytesOf(cached)).length]).toEqual([expectedETag, 0])
      }
    })
  }),
)

it.live("streams a workspace file through a transient read failure, retrying only that chunk", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-workspace-")).path
    yield* Effect.gen(function* () {
      const workspaceID = Environment.ID.make("wrk_asset_test")
      const base = Environment.make(workspaceID, Environment.makeMemoryDriver())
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
        get: () => Effect.succeed(environment), lookup: () => Effect.succeed(environment),
        has: (id) => Effect.succeed(id === workspaceID), availability: () => Effect.succeed({ _tag: "Ready" }),
      })
      yield* environment.files.write("/p/clip.mp4", content)
      const server = yield* makeServer(root, path.join(root, "opencode.db"), {
        overrides: [Environments.node.replace(Layer.succeed(Environments.Service, environments))],
      })
      const info = yield* seed(server.client, server.directory, [assistant("msg_a", [{ type: "text", text: "Rendered `clip.mp4`" }])])
      const database = new Database(server.database)
      database.run("UPDATE session_v2 SET directory = ?, workspace_id = ? WHERE id = ?", ["/p", workspaceID, info.id])
      database.close()
      const asset = yield* assetOf(server.client, info.id, "msg_a:text:0:0")
      expect([asset.path, asset.environmentID]).toEqual(["/p/clip.mp4", workspaceID])
      const contentURL = contentPath(info.id, asset.id)
      const full = yield* expectStatus(server, contentURL, 200)
      expect(full.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(yield* bytesOf(full)).toEqual(content)
      expect(failing.once).toBe(false)
      expect(yield* bytesOf(yield* expectRange(server, contentURL, "bytes=100-105", 206, "bytes 100-105/700000"))).toEqual(content.slice(100, 106))
    })
  }),
)

it.live("serves inline and legacy bytes, rejects unreferenced blobs and isolates another session's blob", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-fallback-")).path
    yield* Effect.gen(function* () {
      const server = yield* makeServer(root, path.join(root, "opencode.db"))
      const legacyBytes = utf8.encode("legacy blob bytes")
      const legacyHash = sha(legacyBytes)
      const unlinkedBytes = utf8.encode("unlinked blob bytes")
      const unlinkedHash = sha(unlinkedBytes)
      const info = yield* seed(server.client, server.directory, [
        user("msg_a", [file(png, "image/png", "shot.png")]),
        assistant("msg_b", [tool("call_read", "read", {}, [{ type: "file", uri: `data:image/gif;base64,${gif}`, mime: "image/gif" }])]),
        user("msg_c", [file(Buffer.from(legacyBytes).toString("base64"), "image/gif", "legacy.gif")], "Legacy"),
        user("msg_d", [file(Buffer.from(unlinkedBytes).toString("base64"), "image/png", "remote.png")], "Remote"),
      ])
      // The message keeps only a "media:" ref, as rows written before the blob store did.
      const database = new Database(server.database)
      database.run("UPDATE session_message SET data = json_set(data, '$.files[0]', json(?)) WHERE id = ?", [
        JSON.stringify({ uri: `media:${legacyHash}`, mime: "image/gif", source: inline, name: "legacy.gif" }), "msg_c",
      ])
      database.run("INSERT INTO blob (hash, mime, bytes, data, time_created) VALUES (?, ?, ?, ?, ?)", [legacyHash, "image/gif", legacyBytes.length, Buffer.from(legacyBytes), Date.now()])
      database.run("INSERT INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, ?, ?, ?)", [info.id, "msg_c", legacyHash, 3])
      database.close()
      const listed = yield* assetsOf(server.client, info.id)
      const inlineFile = listed.data.find((asset) => asset.id === "msg_a:file:0")
      const inlineTool = listed.data.find((asset) => asset.id === "msg_b:tool:call_read:0")
      const legacy = listed.data.find((asset) => asset.id === "msg_c:file:0")
      const unlinked = listed.data.find((asset) => asset.id === "msg_d:file:0")
      if (!inlineFile || !inlineTool || !legacy || !unlinked) throw new Error("Missing seeded assets")
      expect([inlineFile.blobID, inlineFile.path, inlineTool.blobID, inlineTool.path, legacy.blobID, legacy.path, unlinked.blobID, unlinked.path]).toEqual([undefined, undefined, undefined, undefined, undefined, undefined, undefined, undefined])
      expect([inlineFile.key, inlineTool.key, legacy.key, unlinked.key]).toEqual([`sha256:${pngHash}`, `sha256:${sha(gifBytes)}`, `sha256:${legacyHash}`, `sha256:${unlinkedHash}`])
      const full = yield* expectStatus(server, contentPath(info.id, inlineFile.id), 200)
      expectDownload(full, "shot.png", "image/png")
      expect([full.headers.get("cache-control"), full.headers.get("etag"), full.headers.get("accept-ranges")]).toEqual(["private, max-age=31536000, immutable", `"${pngHash}"`, "bytes"])
      expect(yield* bytesOf(full)).toEqual(pngBytes)
      expect(yield* bytesOf(yield* expectStatus(server, contentPath(info.id, inlineTool.id), 200))).toEqual(gifBytes)
      const legacyResponse = yield* expectStatus(server, contentPath(info.id, legacy.id), 200)
      expect([legacyResponse.headers.get("cache-control"), legacyResponse.headers.get("etag")]).toEqual(["private, max-age=31536000, immutable", `"${legacyHash}"`])
      expect(yield* bytesOf(legacyResponse)).toEqual(legacyBytes)
      // A blob_v2 row owned by the session is served only when a blob_ref_v2 links the session to it.
      const blobs = Context.get(server.context, BlobStore.Service)
      const written = yield* blobs.write(Stream.make(unlinkedBytes), { mime: "image/png", sessionID: Session.ID.make(info.id) })
      const checks = new Database(server.database)
      const owned = checks.query("SELECT session_id FROM blob_v2 WHERE id = ?").get(written.id) as { session_id: string }
      const refs = checks.query("SELECT count(*) AS count FROM blob_ref_v2 WHERE blob_id = ?").get(written.id) as { count: number }
      expect([owned.session_id, refs.count]).toEqual([info.id, 0])
      checks.run("UPDATE session_message SET data = json_set(data, '$.files', json('[]')) WHERE id = ?", ["msg_d"])
      checks.close()
      yield* expectError(yield* fetchEffect(server, contentPath(info.id, unlinked.id)), 404, "AssetNotFoundError")
      // Another session's blob_v2 row is not resolved for this session's unlinked asset row.
      const leak = yield* seed(server.client, server.directory, [user("msg_leak", [file(gif, "image/gif", "leak.gif")])])
      const leakAsset = yield* assetOf(server.client, leak.id, "msg_leak:file:0")
      const isolate = new Database(server.database)
      isolate.run("UPDATE session_asset SET key = ?, blob_id = NULL, path = NULL, environment_id = NULL WHERE session_id = ? AND id = ?", [`sha256:${unlinkedHash}`, leak.id, leakAsset.id])
      isolate.run("UPDATE session_message SET data = json_set(data, '$.files', json('[]')) WHERE id = ?", ["msg_leak"])
      isolate.close()
      yield* expectError(yield* fetchEffect(server, contentPath(leak.id, leakAsset.id)), 404, "AssetNotFoundError")
    })
  }),
)

it.live("issues session-scoped tickets, rejects binding and smuggling failures, and redacts ticket URLs", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-tickets-")).path
    yield* Effect.gen(function* () {
      const openRoot = path.join(root, "open")
      const lockedRoot = path.join(root, "locked")
      yield* Effect.promise(() => Promise.all([fs.mkdir(openRoot, { recursive: true }), fs.mkdir(lockedRoot, { recursive: true })]))
      const open = yield* makeServer(openRoot, path.join(openRoot, "opencode.db"))
      const anonymous = yield* seed(open.client, open.directory, [user("msg_a", [file(png, "image/png", "shot.png")])])
      expect((yield* bytesOf(yield* expectStatus(open, contentPath(anonymous.id, "msg_a:file:0"), 200))).length).toBeGreaterThan(0)
      const ticketResponse = yield* ticketRequest(open, anonymous.id, ["msg_a:file:0"])
      expect(yield* jsonOf(ticketResponse)).toEqual({ data: { tickets: {} } })
      yield* expectError(yield* ticketRequest(open, anonymous.id, []), 400, "InvalidRequestError")
      const server = yield* makeServer(lockedRoot, path.join(lockedRoot, "opencode.db"), { password: "secret" })
      const first = yield* seed(server.client, server.directory, [
        user("msg_a", [file(png, "image/png", "shot.png"), file(gif, "image/gif", "clip.gif")]),
      ])
      const second = yield* seed(server.client, server.directory, [user("msg_b", [file(gif, "image/gif", "clip.gif")])])
      const authorization = basic("secret")
      yield* expectError(yield* ticketRequest(server, first.id, ["msg_a:file:0"]), 401, "UnauthorizedError")
      const issuedResponse = yield* ticketRequest(server, first.id, ["msg_a:file:0", "msg_a:file:1"], { authorization })
      expect(issuedResponse.status).toBe(200)
      const issued = (yield* jsonOf(issuedResponse)) as { data: { tickets: Record<string, string>; expires?: number } }
      const ticket = issued.data.tickets["msg_a:file:0"] ?? ""
      const ticketGIF = issued.data.tickets["msg_a:file:1"] ?? ""
      expect(ticket.length > 0 && ticketGIF.length > 0 && (issued.data.expires ?? 0) > Date.now()).toBe(true)
      const firstContent = contentPath(first.id, "msg_a:file:0")
      const secondFile = contentPath(first.id, "msg_a:file:1")
      expect(yield* bytesOf(yield* expectStatus(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`, 200))).toEqual(pngBytes)
      const ticketedHead = yield* expectStatus(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`, 200, { method: "HEAD" })
      expect([ticketedHead.headers.get("content-length"), (yield* bytesOf(ticketedHead)).length]).toEqual([String(pngBytes.length), 0])
      expect(yield* bytesOf(yield* expectRange(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`, "bytes=1-3", 206, `bytes 1-3/${pngBytes.length}`))).toEqual(pngBytes.slice(1, 4))
      expect(yield* bytesOf(yield* expectStatus(server, `${secondFile}?ticket=${encodeURIComponent(ticketGIF)}`, 200))).toEqual(gifBytes)
      yield* expectError(yield* fetchEffect(server, `${secondFile}?ticket=${encodeURIComponent(ticket)}`), 401, "UnauthorizedError")
      yield* expectError(yield* fetchEffect(server, `${firstContent}?ticket=${encodeURIComponent(ticketGIF)}`), 401, "UnauthorizedError")
      const config = { password: Option.some("secret"), username: "opencode" }
      const scope = { sessionID: first.id, assetID: "msg_a:file:0", representationKey: `sha256:${pngHash}` }
      const expired = ServerAuth.issueSessionAssetTicket(config, scope, Date.now() - 2 * ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS * 1000)?.ticket ?? ""
      const rotated = ServerAuth.issueSessionAssetTicket({ ...config, password: Option.some("old") }, scope)?.ticket ?? ""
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
      for (const target of rejected) yield* expectError(yield* fetchEffect(server, target), 401, "UnauthorizedError")
      expect(UrlParams.redactUrl(`${BASE}${firstContent}?ticket=abc`, REDACTED_URL_PARAMS)).toBe(`${BASE}${firstContent}?ticket=REDACTED`)
      const database = new Database(server.database)
      database.run("UPDATE session_asset SET key = ? WHERE session_id = ? AND id = ?", [`sha256:${"0".repeat(64)}`, first.id, "msg_a:file:0"])
      database.close()
      yield* expectError(yield* fetchEffect(server, `${firstContent}?ticket=${encodeURIComponent(ticket)}`), 401, "UnauthorizedError")
      const raw = yield* ServerProcess.start<never, never>({
        hostname: "127.0.0.1", port: 0, password: "secret", app: { version: "test" }, database: { path: ":memory:" },
        config: { directory: root, project: false, content: JSON.stringify({ experimental: { session_asset: true } }) },
        models: { fetch: false }, fs: { filewatcher: false },
      })
      const port = Number(new URL(HttpServer.formatAddress(raw.address)).port)
      const target = `/api/experimental/session/${Session.ID.create()}/asset/msg_a%3Afile%3A0/content`
      expect(yield* Effect.promise(() => rawHttpStatus(port, `${target};ticket=abc`))).toBe(401)
      expect(yield* Effect.promise(() => rawHttpStatus(port, `/x/%2e%2e${target}?ticket=abc`))).toBe(401)
      expect(yield* Effect.promise(() => rawHttpStatus(port, `${target}?ticket=abc`))).toBe(401)
    })
  }),
)

it.live("forbids sandboxed sessions from escaping their workspace and paired machines when disabled", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-confinement-")).path
    yield* Effect.gen(function* () {
      const server = yield* makeServer(root, path.join(root, "opencode.db"), { experimental: { session_asset: true, machines: false } })
      yield* Effect.promise(async () => {
        await fs.mkdir(server.directory, { recursive: true })
        await fs.writeFile(path.join(server.directory, "local.png"), pngBytes)
      })
      const sandboxed = yield* seed(server.client, server.directory, [assistant("msg_sandbox", [{ type: "text", text: "Rendered `local.png`" }])])
      const sandboxAsset = yield* assetOf(server.client, sandboxed.id, "msg_sandbox:text:0:0")
      expect(sandboxAsset.path).toBe(path.join(server.directory, "local.png"))
      const sandboxDatabase = new Database(server.database)
      sandboxDatabase.run("UPDATE session_v2 SET workspace_id = ? WHERE id = ?", ["wrk_sandbox", sandboxed.id])
      sandboxDatabase.close()
      yield* expectError(yield* fetchEffect(server, contentPath(sandboxed.id, sandboxAsset.id)), 403, "ForbiddenError")
      const paired = yield* seed(server.client, server.directory, [assistant("msg_paired", [{ type: "text", text: "Rendered `local.png`" }])])
      const pairedAsset = yield* assetOf(server.client, paired.id, "msg_paired:text:0:0")
      const pairedDatabase = new Database(server.database)
      pairedDatabase.run("UPDATE session_asset SET path = ?, environment_id = ?, key = ? WHERE session_id = ? AND id = ?", ["/remote/clip.png", "linux", "file:linux:/remote/clip.png", paired.id, pairedAsset.id])
      pairedDatabase.close()
      yield* expectError(yield* fetchEffect(server, contentPath(paired.id, pairedAsset.id)), 403, "ForbiddenError")
    })
  }),
)

it.live("hides content a revert removes and fails cleanly for missing rows and a disabled flag", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-content-errors-")).path
    yield* Effect.gen(function* () {
      const server = yield* makeServer(root, path.join(root, "opencode.db"))
      const info = yield* seed(server.client, server.directory, [user("msg_a", [file(png, "image/png", "shot.png")])])
      const content = contentPath(info.id, "msg_a:file:0")
      expect((yield* fetchEffect(server, content)).status).toBe(200)
      yield* Effect.promise(() => server.client.session.revert.stage({ sessionID: info.id, messageID: "msg_a", files: false }))
      yield* expectError(yield* fetchEffect(server, content), 404, "AssetNotFoundError")
      yield* Effect.promise(() => server.client.session.revert.commit({ sessionID: info.id }))
      const checks = new Database(server.database)
      expect((checks.query("SELECT count(*) AS count FROM session_message WHERE session_id = ?").get(info.id) as { count: number }).count).toBe(0)
      checks.close()
      yield* expectError(yield* fetchEffect(server, content), 404, "AssetNotFoundError")
      yield* expectError(yield* fetchEffect(server, contentPath(info.id, "msg_a:file:9")), 404, "AssetNotFoundError")
      yield* expectError(yield* fetchEffect(server, contentPath(Session.ID.create(), "msg_a:file:0")), 404, "SessionNotFoundError")
      const disabledRoot = path.join(root, "disabled")
      yield* Effect.promise(() => fs.mkdir(disabledRoot, { recursive: true }))
      const disabled = yield* makeServer(disabledRoot, path.join(disabledRoot, "opencode.db"), { experimental: { session_asset: false } })
      const missing = Session.ID.create()
      yield* expectError(yield* ticketRequest(disabled, missing, ["msg_a:file:0"]), 503, "ServiceUnavailableError")
      yield* expectError(yield* fetchEffect(disabled, contentPath(missing, "msg_a:file:0")), 503, "ServiceUnavailableError")
    })
  }),
)

function rawHttpStatus(port: number, rawTarget: string) {
  return new Promise<number>((resolve, reject) => {
    const socket = createConnection({ host: "127.0.0.1", port })
    const chunks: string[] = []
    socket.on("connect", () => socket.write(`GET ${rawTarget} HTTP/1.1\r\nHost: 127.0.0.1:${port}\r\nConnection: close\r\n\r\n`))
    socket.on("data", (chunk) => chunks.push(chunk.toString("utf8")))
    socket.on("end", () => {
      const data = chunks.join("")
      const match = /^HTTP\/1\.1 (\d{3})/.exec(data)
      if (!match) return reject(new Error(`Unexpected HTTP response: ${JSON.stringify(data.slice(0, 200))}`))
      resolve(Number(match[1]))
    })
    socket.on("error", reject)
  })
}
