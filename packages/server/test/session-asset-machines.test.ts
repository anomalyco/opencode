import { expect, setDefaultTimeout } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { deflateSync } from "node:zlib"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Session } from "@opencode/schema/session"
import { Global } from "@opencode/util/global"
import { MediaProbe } from "@opencode/util/media-probe"
import { Context, Effect, Layer } from "effect"
import { hostEnvironmentLayer } from "../../core/test/fixture/environment"
import { tempGlobalLayer } from "../../core/test/fixture/global"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ContentHeaders } from "../src/content-headers"
import { ServerFetch } from "../src/fetch"

setDefaultTimeout(30_000)

const BASE = "http://opencode.local"
const PASSWORD = "secret"
const AUTHORIZATION = `Basic ${btoa(`opencode:${PASSWORD}`)}`
// A minimal PDF: catalog, one page, a content stream and its font.
const pdf =
  "JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCAzMDAgMzAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA0NyA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDQwIDI1MCBUZCAoUXVhcnRlcmx5IHJlcG9ydCkgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzMzggMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MDgKJSVFT0YK"
const utf8 = new TextEncoder()

type ServerLike = (request: Request) => Promise<Response>

const request = (server: ServerLike, target: string, init?: RequestInit) =>
  server(new Request(`${BASE}${target}`, init))

const fetchEffect = (server: ServerLike, target: string, init?: RequestInit) =>
  Effect.promise(() => request(server, target, init))

const bytesOf = (response: Response) =>
  Effect.promise(() => response.arrayBuffer().then((body) => new Uint8Array(body)))

const jsonOf = (response: Response) => Effect.promise(() => response.json() as Promise<unknown>)

const contentPath = (sessionID: string, assetID: string) =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/${encodeURIComponent(assetID)}/content`

const thumbPath = (sessionID: string, assetID: string) =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/${encodeURIComponent(assetID)}/thumb`

const ticketPath = (sessionID: string) =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/ticket`

const crcTable = new Uint32Array(256)
for (let index = 0; index < 256; index++) {
  let value = index
  for (let bit = 0; bit < 8; bit++) value = (value & 1) === 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1
  crcTable[index] = value >>> 0
}

const crc32 = (bytes: Uint8Array) => {
  let crc = 0xffffffff
  for (const byte of bytes) crc = crcTable[(crc ^ byte) & 0xff]! ^ (crc >>> 8)
  return (crc ^ 0xffffffff) >>> 0
}

const concat = (parts: ReadonlyArray<Uint8Array>) => {
  const out = new Uint8Array(parts.reduce((total, part) => total + part.length, 0))
  let offset = 0
  for (const part of parts) {
    out.set(part, offset)
    offset += part.length
  }
  return out
}

const pngChunk = (type: string, data: Uint8Array) => {
  const out = new Uint8Array(12 + data.length)
  const view = new DataView(out.buffer)
  view.setUint32(0, data.length)
  out.set(utf8.encode(type), 4)
  out.set(data, 8)
  view.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)))
  return out
}

/** A real RGBA PNG, so the thumbnailer decodes it the way it decodes an upload. */
const pngImage = (width: number, height: number, alpha: number) => {
  const pixels = new Uint8Array(height * (1 + width * 4))
  for (let y = 0; y < height; y++) {
    const row = y * (1 + width * 4)
    for (let x = 0; x < width; x++) {
      const at = row + 1 + x * 4
      pixels[at] = 24
      pixels[at + 1] = 118
      pixels[at + 2] = 210
      pixels[at + 3] = alpha
    }
  }
  const header = new Uint8Array(13)
  const view = new DataView(header.buffer)
  view.setUint32(0, width)
  view.setUint32(4, height)
  header[8] = 8
  header[9] = 6
  return concat([
    new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", header),
    pngChunk("IDAT", new Uint8Array(deflateSync(pixels))),
    pngChunk("IEND", new Uint8Array()),
  ])
}

type ListedAsset = {
  readonly id: string
  readonly type: string
  readonly path?: string
  readonly environmentID?: string
}

type Listed = {
  readonly data: ReadonlyArray<ListedAsset>
  readonly counts: {
    readonly image: number
    readonly video: number
    readonly audio: number
    readonly document: number
  }
}

it.live("serves session assets that live on a paired machine across content and thumbnails", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-machines-")).path
    const directory = path.join(root, "project")
    const database = path.join(root, "opencode.db")
    yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))

    const linuxID = Environment.ID.make("linux")
    const driver = Environment.makeMemoryDriver()
    const base = Environment.make(linuxID, driver, {
      local: false,
      home: Effect.succeed("/home/worker"),
    })
    // Toggled offline for the last case; reads count so a thumbnail can prove it never pulled a video.
    const state = { online: true, reads: 0 }
    const linux: Environment.Interface = {
      ...base,
      files: {
        ...base.files,
        read: (file, range) =>
          Effect.suspend(() => {
            state.reads += 1
            if (!state.online)
              return Effect.fail(new Environment.Failed({ path: file, cause: "offline", transient: true }))
            return base.files.read(file, range)
          }),
      },
    }

    const photo = pngImage(600, 300, 255)
    const clip = new Uint8Array(4096).fill(29)
    const report = Uint8Array.from(Buffer.from(pdf, "base64"))
    yield* linux.files.write("/work/photo.png", photo)
    yield* linux.files.write("/home/worker/clip.mp4", clip)
    yield* linux.files.write("/work/report.pdf", report)

    const local = yield* Layer.build(hostEnvironmentLayer).pipe(
      Effect.map((context) => Context.get(context, Environment.Service)),
    )
    const environments = Environments.Service.of({
      get: (id) => Effect.succeed(id === linuxID ? linux : local),
      lookup: (id) => Effect.succeed(id === linuxID ? linux : local),
      has: (id) => Effect.succeed(id === linuxID || id === Environment.localID),
      availability: (id) =>
        id === linuxID && !state.online
          ? Effect.succeed({ _tag: "Unavailable" as const, error: new Error("linux is offline") })
          : Effect.succeed({ _tag: "Ready" as const }),
    })

    const server = yield* ServerFetch.make(
      {
        app: { version: "test" },
        database: { path: database },
        password: PASSWORD,
        config: {
          directory: root,
          project: false,
          content: JSON.stringify({ experimental: { session_asset: true } }),
        },
        models: { fetch: false },
        fs: { filewatcher: false },
      },
      {
        overrides: [
          Global.node.replace(tempGlobalLayer),
          Environments.node.replace(Layer.succeed(Environments.Service, environments)),
        ],
      },
    )

    const client = OpenCode.make({
      baseUrl: BASE,
      headers: { authorization: AUTHORIZATION },
      fetch: Object.assign(
        (input: string | URL | Request, init?: RequestInit) =>
          server(new Request(input instanceof Request ? input.url : input, init)),
        { preconnect: fetch.preconnect },
      ),
    })

    // The image is copied there, the document is written there, and the video is named by the finished reply.
    const messages: SessionMessageInfo[] = [
      {
        id: "msg_a",
        type: "assistant",
        agent: "build",
        model: { providerID: "test", id: "test" },
        content: [
          {
            type: "tool",
            id: "call_copy",
            name: "machine_copy",
            executed: true,
            state: {
              status: "completed",
              input: { from: "linux:/photos/photo.png", to: "linux:/work/photo.png" },
              content: [{ type: "text", text: "Copied it" }],
            },
            time: { created: 100, ran: 101, completed: 102 },
          },
          {
            type: "tool",
            id: "call_write",
            name: "write",
            executed: true,
            state: {
              status: "completed",
              input: { path: "linux:/work/report.pdf", content: "" },
              content: [{ type: "text", text: "Wrote it" }],
            },
            time: { created: 103, ran: 104, completed: 105 },
          },
          { type: "text", text: "The clip is at `linux:~/clip.mp4`." },
        ],
        finish: "stop",
        time: { created: 100, completed: 110 },
      },
    ]
    const sessionID = Session.ID.create()
    const info = yield* Effect.promise(async () => {
      const template = await client.session.create({ title: "Machines", location: { directory } })
      return client.experimental.session.import({
        info: { ...template, id: sessionID },
        location: { directory },
        messages,
      })
    })

    const listed = yield* Effect.promise(async () => {
      const response = await request(server, `/api/experimental/session/${info.id}/asset?counts=true`, {
        headers: { authorization: AUTHORIZATION },
      })
      expect(response.status).toBe(200)
      return (await response.json()) as Listed
    })
    expect(listed.data).toHaveLength(3)
    expect(listed.counts).toEqual({ image: 1, video: 1, audio: 0, document: 1 })
    expect(listed.data.map((asset) => asset.environmentID)).toEqual(["linux", "linux", "linux"])

    const findAsset = (type: string) => {
      const found = listed.data.find((asset) => asset.type === type)
      if (found === undefined) throw new Error(`Missing ${type} asset`)
      return found
    }
    const imageAsset = findAsset("image")
    const videoAsset = findAsset("video")
    const documentAsset = findAsset("document")
    expect(imageAsset.path).toBe("/work/photo.png")
    expect(videoAsset.path).toBe("/home/worker/clip.mp4")
    expect(documentAsset.path).toBe("/work/report.pdf")

    const ticketResponse = yield* fetchEffect(server, ticketPath(info.id), {
      method: "POST",
      headers: { authorization: AUTHORIZATION },
    })
    expect(ticketResponse.status).toBe(200)
    const issued = (yield* jsonOf(ticketResponse)) as { data: { ticket?: string; expires?: number } }
    const ticket = issued.data.ticket ?? ""
    expect(ticket).toMatch(/^\d+\.[A-Za-z0-9_-]+$/)
    expect(issued.data.expires ?? 0).toBeGreaterThan(Date.now())

    const ticketed = (target: string) => `${target}?ticket=${encodeURIComponent(ticket)}`
    const checkContent = (input: {
      readonly assetID: string
      readonly name: string
      readonly mime: string
      readonly bytes: Uint8Array<ArrayBuffer>
    }) =>
      Effect.gen(function* () {
        const url = ticketed(contentPath(info.id, input.assetID))
        const full = yield* fetchEffect(server, url)
        expect(full.status).toBe(200)
        expect(full.headers.get("content-type")).toBe(input.mime)
        expect(full.headers.get("content-disposition")).toBe(
          ContentHeaders.download({ path: input.name, mime: input.mime })["content-disposition"],
        )
        expect(full.headers.get("content-security-policy")).toBe(ContentHeaders.CONTENT_SECURITY_POLICY)
        expect(full.headers.get("accept-ranges")).toBe("bytes")
        const etag = full.headers.get("etag") ?? ""
        expect(etag).toMatch(/^W\/"[0-9a-f]+-[0-9a-f]+"$/)
        expect(yield* bytesOf(full)).toEqual(input.bytes)

        const partial = yield* fetchEffect(server, url, { headers: { range: "bytes=2-5" } })
        expect(partial.status).toBe(206)
        expect(partial.headers.get("content-range")).toBe(`bytes 2-5/${input.bytes.length}`)
        expect(yield* bytesOf(partial)).toEqual(input.bytes.slice(2, 6))

        const notModified = yield* fetchEffect(server, url, { headers: { "if-none-match": etag } })
        expect(notModified.status).toBe(304)
        expect((yield* bytesOf(notModified)).length).toBe(0)
      })

    yield* checkContent({ assetID: imageAsset.id, name: "photo.png", mime: "image/png", bytes: photo })
    yield* checkContent({ assetID: documentAsset.id, name: "report.pdf", mime: "application/pdf", bytes: report })

    const other = yield* Effect.promise(() => client.session.create({ title: "Other", location: { directory } }))
    const otherTicketResponse = yield* fetchEffect(server, ticketPath(other.id), {
      method: "POST",
      headers: { authorization: AUTHORIZATION },
    })
    const otherTicket =
      ((yield* jsonOf(otherTicketResponse)) as { data: { ticket?: string } }).data.ticket ?? ""
    expect(otherTicket).not.toBe("")
    const wrongTicket = yield* fetchEffect(
      server,
      `${contentPath(info.id, imageAsset.id)}?ticket=${encodeURIComponent(otherTicket)}`,
    )
    expect(wrongTicket.status).toBe(401)
    expect(yield* jsonOf(wrongTicket)).toMatchObject({ _tag: "UnauthorizedError" })

    const thumbURL = (assetID: string) =>
      `${thumbPath(info.id, assetID)}?w=256&ticket=${encodeURIComponent(ticket)}`
    const thumb = yield* fetchEffect(server, thumbURL(imageAsset.id))
    expect(thumb.status).toBe(200)
    expect(thumb.headers.get("content-type")).toBe("image/jpeg")
    expect(thumb.headers.get("cache-control")).toBe("private, no-cache, no-transform")
    const thumbBytes = yield* bytesOf(thumb)
    expect(MediaProbe.probe(thumbBytes)).toMatchObject({ width: 256, height: 256 })
    const thumbEtag = thumb.headers.get("etag") ?? ""
    expect(thumbEtag).toMatch(/^W\/"thumb-[0-9a-f]{16}"$/)
    const repeated = yield* fetchEffect(server, thumbURL(imageAsset.id), {
      headers: { "if-none-match": thumbEtag },
    })
    expect(repeated.status).toBe(304)
    expect((yield* bytesOf(repeated)).length).toBe(0)

    // A remote video's poster would need its bytes over the link, and a document has no picture at all.
    state.reads = 0
    const videoThumb = yield* fetchEffect(server, thumbURL(videoAsset.id))
    expect(videoThumb.status).toBe(404)
    expect(yield* jsonOf(videoThumb)).toMatchObject({ _tag: "AssetNotFoundError" })
    expect(state.reads).toBe(0)
    const documentThumb = yield* fetchEffect(server, thumbURL(documentAsset.id))
    expect(documentThumb.status).toBe(404)
    expect(yield* jsonOf(documentThumb)).toMatchObject({ _tag: "AssetNotFoundError" })
    expect(state.reads).toBe(0)

    // The machine drops mid-read: the content route answers 503 rather than a partial file.
    state.online = false
    const offline = yield* fetchEffect(server, ticketed(contentPath(info.id, imageAsset.id)))
    expect(offline.status).toBe(503)
    expect(yield* jsonOf(offline)).toMatchObject({ _tag: "ServiceUnavailableError" })
  }),
)
