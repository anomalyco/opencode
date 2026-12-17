import { Database } from "bun:sqlite"
import { expect, spyOn } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { deflateSync } from "node:zlib"
import { OpenCode, type ExperimentalSessionAssetOutput, type SessionMessageInfo } from "@opencode/client"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Photon } from "@opencode/core/image/photon"
import { Session } from "@opencode/schema/session"
import type { Replacements } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { MediaProbe } from "@opencode/util/media-probe"
import { Context, Effect, Exit, Layer, Option, Scope } from "effect"
import { tempGlobalLayer } from "../../core/test/fixture/global"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerAuth } from "../src/auth"
import { ServerFetch } from "../src/fetch"
import { AssetThumb, makeThumbCache } from "../src/handlers/session-asset-thumb"
import { serveRoutes } from "./fixture/routes"

const created = { created: 100 }
const inline = { type: "inline" } as const
const BASE = "http://opencode.local"
const utf8 = new TextEncoder()
const ffmpeg = Bun.which("ffmpeg") ?? undefined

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

const thumbPath = (sessionID: string, assetID: string, query = "") =>
  `/api/experimental/session/${encodeURIComponent(sessionID)}/asset/${encodeURIComponent(assetID)}/thumb${query}`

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

const memoryEnvironment = (workspaceID: Environment.ID) => {
  const driver = Environment.makeMemoryDriver()
  const base = Environment.make(workspaceID, driver)
  const reads = { count: 0 }
  const environment: Environment.Interface = {
    ...base,
    files: {
      ...base.files,
      read: (file, range) =>
        Effect.suspend(() => {
          reads.count += 1
          return base.files.read(file, range)
        }),
    },
  }
  const environments = Environments.Service.of({
    get: () => Effect.succeed(environment),
    lookup: () => Effect.succeed(environment),
    has: (id) => Effect.succeed(id === workspaceID),
    availability: () => Effect.succeed({ _tag: "Ready" }),
  })
  return { environment, environments, reads }
}

const findAsset = (listed: ExperimentalSessionAssetOutput, id: string) => {
  const found = listed.data.find((asset) => asset.id === id)
  if (found === undefined) throw new Error(`Missing asset ${id}`)
  return found
}

const findNamed = (listed: ExperimentalSessionAssetOutput, name: string) => {
  const found = listed.data.find((asset) => asset.name === name)
  if (found === undefined) throw new Error(`Missing asset named ${name}`)
  return found
}

const base64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64")

const concat = (parts: ReadonlyArray<Uint8Array>) => {
  const out = new Uint8Array(parts.reduce((total, part) => total + part.length, 0))
  let offset = 0
  for (const part of parts) {
    out.set(part, offset)
    offset += part.length
  }
  return out
}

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

/** A tiny PNG whose IHDR declares a 100-megapixel image, far past the decoder's pixel budget. */
const pixelBomb = () => {
  const header = new Uint8Array(13)
  const view = new DataView(header.buffer)
  view.setUint32(0, 10_000)
  view.setUint32(4, 10_000)
  header[8] = 8
  header[9] = 6
  return concat([
    new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", header),
    pngChunk("IDAT", new Uint8Array(deflateSync(new Uint8Array()))),
    pngChunk("IEND", new Uint8Array()),
  ])
}

/** 16-bit mono PCM silence, whose header carries exactly the requested duration. */
const wavBytes = (milliseconds: number) => {
  const sampleRate = 8000
  const data = new Uint8Array(Math.round((sampleRate * milliseconds) / 1000) * 2)
  const out = new Uint8Array(44 + data.length)
  const view = new DataView(out.buffer)
  out.set(utf8.encode("RIFF"), 0)
  view.setUint32(4, 36 + data.length, true)
  out.set(utf8.encode("WAVE"), 8)
  out.set(utf8.encode("fmt "), 12)
  view.setUint32(16, 16, true)
  view.setUint16(20, 1, true)
  view.setUint16(22, 1, true)
  view.setUint32(24, sampleRate, true)
  view.setUint32(28, sampleRate * 2, true)
  view.setUint16(32, 2, true)
  view.setUint16(34, 16, true)
  out.set(utf8.encode("data"), 36)
  view.setUint32(40, data.length, true)
  out.set(data, 44)
  return out
}

const makeVideo = async (directory: string, name: string, seconds: string) => {
  if (ffmpeg === undefined) throw new Error("ffmpeg is required to make a test video")
  const target = path.join(directory, name)
  const child = Bun.spawn(
    [ffmpeg, "-y", "-f", "lavfi", "-i", `color=c=blue:s=320x180:d=${seconds}`, "-pix_fmt", "yuv420p", target],
    { stdin: "ignore", stdout: "ignore", stderr: "ignore" },
  )
  const code = await child.exited
  if (code !== 0) throw new Error(`ffmpeg exited with ${code}`)
  return new Uint8Array(await Bun.file(target).arrayBuffer())
}

// ffmpeg is a host tool, not a dependency: a machine without it skips the poster tests instead of failing.
const registerVideo = <A, E>(name: string, body: () => Effect.Effect<A, E, Scope.Scope>) => {
  if (ffmpeg === undefined) return it.live.skip(name, body)
  it.live(name, body)
}

it.live("snaps thumbnail widths, keeps transparency as PNG and reuses the disk cache", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-buckets-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const opaque = pngImage(600, 300, 255)
      const transparent = pngImage(400, 200, 0)
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [
            { data: base64(opaque), mime: "image/png", source: inline, name: "wide.png" },
            { data: base64(transparent), mime: "image/png", source: inline, name: "alpha.png" },
          ],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const wide = findAsset(listed, "msg_a:file:0")
      const alpha = findAsset(listed, "msg_a:file:1")
      expect(wide.blobID).toMatch(/^blob_/)

      const thumb = (assetID: string, query = "") => fetchEffect(server, thumbPath(info.id, assetID, query))

      const original = yield* thumb(wide.id)
      expect(original.status).toBe(200)
      expect(original.headers.get("content-type")).toBe("image/jpeg")
      const originalBytes = yield* bytesOf(original)
      expect(MediaProbe.probe(originalBytes)).toMatchObject({ width: 256, height: 256 })
      const originalEtag = original.headers.get("etag") ?? ""
      expect(originalEtag).toMatch(/^"thumb-[0-9a-f]{16}"$/)

      // w=100 is below the first bucket, so it is the same 256 thumbnail, byte for byte.
      const narrow = yield* thumb(wide.id, "?w=100")
      expect(narrow.headers.get("content-type")).toBe("image/jpeg")
      expect(narrow.headers.get("etag")).toBe(originalEtag)
      expect(yield* bytesOf(narrow)).toEqual(originalBytes)

      // w=320 snaps up to 512; a 300px-tall square is not upscaled.
      const large = yield* thumb(wide.id, "?w=320")
      expect(large.headers.get("content-type")).toBe("image/jpeg")
      expect(MediaProbe.probe(yield* bytesOf(large))).toMatchObject({ width: 300, height: 300 })

      const contain = yield* thumb(wide.id, "?w=800&fit=contain")
      expect(contain.headers.get("content-type")).toBe("image/jpeg")
      expect(MediaProbe.probe(yield* bytesOf(contain))).toMatchObject({ width: 512, height: 256 })

      const alphaOriginal = yield* thumb(alpha.id)
      expect(alphaOriginal.status).toBe(200)
      expect(alphaOriginal.headers.get("content-type")).toBe("image/png")
      expect(MediaProbe.probe(yield* bytesOf(alphaOriginal))).toMatchObject({ width: 200, height: 200 })

      const cache = path.join(Context.get(server.context, Global.Service).cache, "asset-thumbs")
      const entries = (yield* Effect.promise(() => fs.readdir(cache))).toSorted()
      expect(entries.length).toBe(4)
      expect(entries.every((entry) => entry.endsWith(".jpg") || entry.endsWith(".png"))).toBe(true)

      // The second request for the same key reads the file on disk instead of producing again.
      const cached = yield* thumb(wide.id)
      expect(yield* bytesOf(cached)).toEqual(originalBytes)
      expect((yield* Effect.promise(() => fs.readdir(cache))).toSorted()).toEqual(entries)

      const notModified = yield* fetchEffect(server, thumbPath(info.id, wide.id), {
        headers: { "if-none-match": originalEtag },
      })
      expect(notModified.status).toBe(304)
      expect((yield* bytesOf(notModified)).length).toBe(0)

      const head = yield* fetchEffect(server, thumbPath(info.id, wide.id), { method: "HEAD" })
      expect(head.status).toBe(200)
      expect(head.headers.get("content-length")).toBe(String(originalBytes.length))
      expect((yield* bytesOf(head)).length).toBe(0)
    })
  }),
)

it.live("deduplicates concurrent thumbnail production and serves a disk hit", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-cache-")).path
    const cache = makeThumbCache({ directory: path.join(root, "thumbs") })
    const produced = { count: 0 }
    // Slow enough that every reader has joined the flight before it settles.
    const produce = Effect.sleep("20 millis").pipe(
      Effect.andThen(
        Effect.sync(() => {
          produced.count += 1
          return { bytes: new Uint8Array([1, 2, 3]), mime: "image/jpeg" as const }
        }),
      ),
    )
    const results = yield* Effect.all(
      Array.from({ length: 5 }, () => cache.getOrCreate("same", produce)),
      { concurrency: "unbounded" },
    )
    expect(produced.count).toBe(1)
    expect(results.map((result) => result?.bytes)).toEqual(Array.from({ length: 5 }, () => new Uint8Array([1, 2, 3])))

    const cached = yield* cache.getOrCreate("same", produce)
    expect(produced.count).toBe(1)
    expect(cached?.bytes).toEqual(new Uint8Array([1, 2, 3]))
  }),
)

it.live("evicts the least recently used thumbnail when the cache exceeds its byte budget", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-lru-")).path
    const directory = path.join(root, "thumbs")
    const cache = makeThumbCache({ directory, maxBytes: 700 })
    const produce = (fill: number) => Effect.succeed({ bytes: new Uint8Array(300).fill(fill), mime: "image/jpeg" as const })

    yield* cache.getOrCreate("a", produce(1))
    const first = (yield* Effect.promise(() => fs.readdir(directory)))[0]!
    yield* Effect.promise(() => fs.utimes(path.join(directory, first), new Date(1000), new Date(1000)))

    yield* cache.getOrCreate("b", produce(2))
    const second = (yield* Effect.promise(() => fs.readdir(directory))).find((name) => name !== first)!
    yield* Effect.promise(() => fs.utimes(path.join(directory, second), new Date(2000), new Date(2000)))

    // 900 bytes over a 700 byte budget: both old entries go, so the new one stays.
    yield* cache.getOrCreate("c", produce(3))
    const left = yield* Effect.promise(() => fs.readdir(directory))
    expect(left.length).toBe(1)
    expect(new Uint8Array(yield* Effect.promise(() => Bun.file(path.join(directory, left[0]!)).bytes()))).toEqual(
      new Uint8Array(300).fill(3),
    )

    const producedAgain = { count: 0 }
    const hit = yield* cache.getOrCreate(
      "c",
      Effect.sync(() => {
        producedAgain.count += 1
        return { bytes: new Uint8Array(300), mime: "image/jpeg" as const }
      }),
    )
    expect(producedAgain.count).toBe(0)
    expect(hit?.bytes).toEqual(new Uint8Array(300).fill(3))

    yield* cache.getOrCreate(
      "a",
      Effect.sync(() => {
        producedAgain.count += 1
        return { bytes: new Uint8Array(300).fill(9), mime: "image/jpeg" as const }
      }),
    )
    expect(producedAgain.count).toBe(1)
  }),
)

it.live("releases waiters and retries after a failed thumbnail production", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-failure-")).path
    const cache = makeThumbCache({ directory: path.join(root, "thumbs") })
    const attempted = { count: 0 }
    const failing = Effect.sleep("20 millis").pipe(
      Effect.andThen(
        Effect.sync(() => {
          attempted.count += 1
          throw new Error("decode failed")
        }),
      ),
    )
    const exits = yield* Effect.all(
      Array.from({ length: 4 }, () => cache.getOrCreate("bad", failing).pipe(Effect.exit)),
      { concurrency: "unbounded" },
    )
    expect(exits.every((exit) => Exit.isFailure(exit))).toBe(true)
    expect(attempted.count).toBe(1)

    const recovered = yield* cache.getOrCreate(
      "bad",
      Effect.succeed({ bytes: new Uint8Array([7]), mime: "image/jpeg" as const }),
    )
    expect(recovered?.bytes).toEqual(new Uint8Array([7]))
  }),
)

it.live("revalidates a live local image thumbnail and follows an overwrite", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-live-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { session_asset: true } })
      const original = pngImage(600, 300, 255)
      const replacement = pngImage(400, 200, 0)
      yield* Effect.promise(() =>
        fs.mkdir(server.directory, { recursive: true }).then(() =>
          fs.writeFile(path.join(server.directory, "photo.png"), original),
        ),
      )
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Here is `photo.png` for you." }],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:text:0:0")
      expect(asset.path).toBe(path.join(server.directory, "photo.png"))
      const target = thumbPath(info.id, asset.id)

      const first = yield* fetchEffect(server, target)
      expect(first.status).toBe(200)
      expect(first.headers.get("content-type")).toBe("image/jpeg")
      expect(first.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(first.headers.get("last-modified")).toBeTruthy()
      const firstEtag = first.headers.get("etag") ?? ""
      expect(firstEtag).toMatch(/^W\/"thumb-[0-9a-f]{16}"$/)
      const firstBytes = yield* bytesOf(first)
      expect(MediaProbe.probe(firstBytes)).toMatchObject({ width: 256, height: 256 })

      const revalidated = yield* fetchEffect(server, target, { headers: { "if-none-match": firstEtag } })
      expect(revalidated.status).toBe(304)
      expect(revalidated.headers.get("etag")).toBe(firstEtag)
      expect((yield* bytesOf(revalidated)).length).toBe(0)

      yield* Effect.promise(() => fs.writeFile(path.join(server.directory, "photo.png"), replacement))
      const changed = yield* fetchEffect(server, target, { headers: { "if-none-match": firstEtag } })
      expect(changed.status).toBe(200)
      const changedEtag = changed.headers.get("etag") ?? ""
      expect(changedEtag).toMatch(/^W\/"thumb-/)
      expect(changedEtag).not.toBe(firstEtag)
      expect(changed.headers.get("content-type")).toBe("image/png")
      const changedBytes = yield* bytesOf(changed)
      expect(MediaProbe.probe(changedBytes)).toMatchObject({ width: 200, height: 200 })
      expect(changedBytes).not.toEqual(firstBytes)
    })
  }),
)

it.live("rejects a pixel-bomb image with 404 before invoking the Photon decoder", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-bomb-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: base64(pixelBomb()), mime: "image/png", source: inline, name: "bomb.png" }],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:file:0")
      expect(asset.type).toBe("image")
      const spy = spyOn(Photon, "thumb")
      yield* Effect.gen(function* () {
        const thumb = yield* fetchEffect(server, thumbPath(info.id, asset.id))
        expect(thumb.status).toBe(404)
        expect(yield* jsonOf(thumb)).toMatchObject({ _tag: "AssetNotFoundError" })
        // The size guard rejects the header before the WASM decoder is ever called.
        expect(spy.mock.calls.length).toBe(0)
      }).pipe(Effect.ensuring(Effect.sync(() => spy.mockRestore())))
    })
  }),
)

it.live("keeps a live image's blob fallback revalidating instead of immutable", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-image-fallback-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const absolute = path.join(server.directory, "shot.png")
      const image = pngImage(600, 300, 255)
      yield* Effect.promise(async () => {
        await fs.mkdir(server.directory, { recursive: true })
        await fs.writeFile(absolute, image)
      })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [
            {
              data: base64(image),
              mime: "image/png",
              source: { type: "uri", uri: `file://${absolute}` },
              name: "shot.png",
            },
          ],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:file:0")
      expect(asset.type).toBe("image")
      expect(asset.path).toBe(absolute)
      expect(asset.blobID).toMatch(/^blob_/)

      yield* Effect.promise(() => fs.unlink(absolute))
      const target = thumbPath(info.id, asset.id)
      const thumb = yield* fetchEffect(server, target)
      expect(thumb.status).toBe(200)
      expect(thumb.headers.get("content-type")).toBe("image/jpeg")
      expect(thumb.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      const etag = thumb.headers.get("etag") ?? ""
      expect(etag).toMatch(/^W\/"thumb-[0-9a-f]{16}"$/)
      expect(MediaProbe.probe(yield* bytesOf(thumb))).toMatchObject({ width: 256, height: 256 })

      const revalidated = yield* fetchEffect(server, target, { headers: { "if-none-match": etag } })
      expect(revalidated.status).toBe(304)
      expect(revalidated.headers.get("cache-control")).toBe("private, no-cache, no-transform")
      expect(revalidated.headers.get("etag")).toBe(etag)
    })
  }),
)

registerVideo("renders local video posters for both fits and falls back for a short clip", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-video-")).path
    yield* Effect.gen(function* () {
      const media = path.join(root, "media")
      yield* Effect.promise(() => fs.mkdir(media, { recursive: true }))
      const long = yield* Effect.promise(() => makeVideo(media, "long.mp4", "1.0"))
      const short = yield* Effect.promise(() => makeVideo(media, "short.mp4", "0.2"))
      const server = yield* start({ root, experimental: { session_asset: true } })
      yield* Effect.promise(() =>
        fs.mkdir(server.directory, { recursive: true }).then(() =>
          Promise.all([
            fs.writeFile(path.join(server.directory, "long.mp4"), long),
            fs.writeFile(path.join(server.directory, "short.mp4"), short),
          ]),
        ),
      )
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Rendered `long.mp4` and `short.mp4`." }],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const longAsset = findNamed(listed, "long.mp4")
      const shortAsset = findNamed(listed, "short.mp4")
      expect(longAsset.type).toBe("video")
      expect(longAsset.path).toBe(path.join(server.directory, "long.mp4"))

      const cover = yield* fetchEffect(server, thumbPath(info.id, longAsset.id))
      expect(cover.status).toBe(200)
      expect(cover.headers.get("content-type")).toBe("image/jpeg")
      const coverEtag = cover.headers.get("etag") ?? ""
      expect(coverEtag).toMatch(/^W\/"thumb-/)
      expect(MediaProbe.probe(yield* bytesOf(cover))).toMatchObject({ width: 256, height: 256 })

      // A frame at 0.5s for the one-second clip; the cached key is per bucket and fit.
      const contain = yield* fetchEffect(server, thumbPath(info.id, longAsset.id, "?fit=contain"))
      expect(contain.status).toBe(200)
      expect(contain.headers.get("content-type")).toBe("image/jpeg")
      expect(MediaProbe.probe(yield* bytesOf(contain))).toMatchObject({ width: 256, height: 144 })

      const revalidated = yield* fetchEffect(server, thumbPath(info.id, longAsset.id), {
        headers: { "if-none-match": coverEtag },
      })
      expect(revalidated.status).toBe(304)

      // 0.5s is past the end of the 0.2s clip, so its poster comes from the first frame instead.
      const fallback = yield* fetchEffect(server, thumbPath(info.id, shortAsset.id))
      expect(fallback.status).toBe(200)
      expect(fallback.headers.get("content-type")).toBe("image/jpeg")
      expect(MediaProbe.probe(yield* bytesOf(fallback))).toMatchObject({ width: 256, height: 256 })
    })
  }),
)

registerVideo("renders a poster for a blob-backed video and answers 304", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-video-blob-")).path
    yield* Effect.gen(function* () {
      const media = path.join(root, "media")
      yield* Effect.promise(() => fs.mkdir(media, { recursive: true }))
      const clip = yield* Effect.promise(() => makeVideo(media, "clip.mp4", "1.0"))
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [{ data: base64(clip), mime: "video/mp4", source: inline, name: "clip.mp4" }],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findAsset(listed, "msg_a:file:0")
      expect(asset.type).toBe("video")
      expect(asset.blobID).toMatch(/^blob_/)

      const poster = yield* fetchEffect(server, thumbPath(info.id, asset.id))
      expect(poster.status).toBe(200)
      expect(poster.headers.get("content-type")).toBe("image/jpeg")
      const etag = poster.headers.get("etag") ?? ""
      expect(etag).toMatch(/^"thumb-[0-9a-f]{16}"$/)
      expect(MediaProbe.probe(yield* bytesOf(poster))).toMatchObject({ width: 256, height: 256 })

      const contain = yield* fetchEffect(server, thumbPath(info.id, asset.id, "?fit=contain"))
      expect(contain.status).toBe(200)
      expect(MediaProbe.probe(yield* bytesOf(contain))).toMatchObject({ width: 256, height: 144 })

      const revalidated = yield* fetchEffect(server, thumbPath(info.id, asset.id), {
        headers: { "if-none-match": etag },
      })
      expect(revalidated.status).toBe(304)
      expect((yield* bytesOf(revalidated)).length).toBe(0)
    })
  }),
)

registerVideo("falls back to the stored blob poster after the local video file is deleted", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-video-fallback-")).path
    yield* Effect.gen(function* () {
      const media = path.join(root, "media")
      yield* Effect.promise(() => fs.mkdir(media, { recursive: true }))
      const clip = yield* Effect.promise(() => makeVideo(media, "clip.mp4", "1.0"))
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      const absolute = path.join(server.directory, "clip.mp4")
      yield* Effect.promise(() => fs.mkdir(server.directory, { recursive: true }))
      yield* Effect.promise(() => fs.writeFile(absolute, clip))
      // The file it was read from names the path, and its bytes are stored as a blob, as a prompt attachment has both.
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [
            {
              data: base64(clip),
              mime: "video/mp4",
              source: { type: "uri", uri: `file://${absolute}` },
              name: "clip.mp4",
            },
          ],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findNamed(listed, "clip.mp4")
      expect(asset.type).toBe("video")
      expect(asset.path).toBe(absolute)
      expect(asset.blobID).toMatch(/^blob_/)

      // The file is gone, so the poster now comes from the blob the message stored.
      yield* Effect.promise(() => fs.unlink(absolute))
      const poster = yield* fetchEffect(server, thumbPath(info.id, asset.id))
      expect(poster.status).toBe(200)
      expect(poster.headers.get("content-type")).toBe("image/jpeg")
      expect(MediaProbe.probe(yield* bytesOf(poster))).toMatchObject({ width: 256, height: 256 })

      const revalidated = yield* fetchEffect(server, thumbPath(info.id, asset.id), {
        headers: { "if-none-match": poster.headers.get("etag") ?? "" },
      })
      expect(revalidated.status).toBe(304)
    })
  }),
)

it.live("refuses a remote workspace video thumbnail without reading its bytes", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-remote-")).path
    yield* Effect.gen(function* () {
      const workspaceID = Environment.ID.make("wrk_asset_thumb_test")
      const memory = memoryEnvironment(workspaceID)
      yield* memory.environment.files.write("/p/clip.mp4", new Uint8Array(2048))
      const server = yield* start({
        root,
        experimental: { machines: true, session_asset: true },
        overrides: [
          Environments.node.replace(Layer.succeed(Environments.Service, memory.environments)),
        ],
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
      const database = new Database(server.database)
      database.run("UPDATE session_v2 SET directory = ?, workspace_id = ? WHERE id = ?", [
        "/p",
        workspaceID,
        info.id,
      ])
      database.close()
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findNamed(listed, "clip.mp4")
      expect(asset.type).toBe("video")
      expect(asset.path).toBe("/p/clip.mp4")
      expect(asset.environmentID).toBe(workspaceID)

      memory.reads.count = 0
      const thumb = yield* fetchEffect(server, thumbPath(info.id, asset.id))
      expect(thumb.status).toBe(404)
      expect(yield* jsonOf(thumb)).toMatchObject({ _tag: "AssetNotFoundError" })
      // A poster is never worth pulling the whole file over the link.
      expect(memory.reads.count).toBe(0)
    })
  }),
)

it.live("fails fast with 404 when AssetThumb is unsupported without reading source bytes", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-unsupported-")).path
    yield* Effect.gen(function* () {
      const workspaceID = Environment.ID.make("wrk_asset_thumb_unsupported_test")
      const memory = memoryEnvironment(workspaceID)
      yield* memory.environment.files.write("/p/photo.png", pngImage(600, 300, 255))
      const directory = path.join(root, "project")
      const database = path.join(root, "opencode.db")
      const handler = yield* ServerFetch.make(
        {
          app: { version: "test" },
          database: { path: database },
          config: {
            directory: root,
            project: false,
            content: JSON.stringify({ experimental: { machines: true, session_asset: true } }),
          },
          models: { fetch: false },
          fs: { filewatcher: false },
        },
        {
          overrides: [
            Global.node.replace(tempGlobalLayer),
            AssetThumb.node.replace(AssetThumb.unsupportedLayer),
            Environments.node.replace(Layer.succeed(Environments.Service, memory.environments)),
          ],
        },
      )
      const server = {
        fetch: (input: string | URL, init?: RequestInit) => handler(new Request(input, init)),
        directory,
        database,
        client: clientFor((input, init) => handler(new Request(input, init))),
      }
      const info = yield* seed(server.client, directory, [
        {
          id: "msg_a",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Edited `photo.png`" }],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const sessionDatabase = new Database(database)
      sessionDatabase.run("UPDATE session_v2 SET directory = ?, workspace_id = ? WHERE id = ?", [
        "/p",
        workspaceID,
        info.id,
      ])
      sessionDatabase.close()
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const asset = findNamed(listed, "photo.png")
      expect(asset.type).toBe("image")
      expect(asset.path).toBe("/p/photo.png")
      expect(asset.environmentID).toBe(workspaceID)

      memory.reads.count = 0
      const thumb = yield* fetchEffect(server, thumbPath(info.id, asset.id))
      expect(thumb.status).toBe(404)
      expect(yield* jsonOf(thumb)).toMatchObject({ _tag: "AssetNotFoundError" })
      expect(memory.reads.count).toBe(0)
    })
  }),
)

it.live("returns 404 for audio and unsupported images, hides reverted assets and fails with the flag off", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-errors-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { session_asset: true } })
      const wav = wavBytes(1000)
      const svg = utf8.encode(
        '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>',
      )
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [
            { data: base64(wav), mime: "audio/wav", source: inline, name: "beep.wav" },
            { data: base64(svg), mime: "image/svg+xml", source: inline, name: "badge.svg" },
          ],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const audio = findAsset(listed, "msg_a:file:0")
      const image = findAsset(listed, "msg_a:file:1")
      expect(audio.type).toBe("audio")
      expect(image.type).toBe("image")

      const audioThumb = yield* fetchEffect(server, thumbPath(info.id, audio.id))
      expect(audioThumb.status).toBe(404)
      expect(yield* jsonOf(audioThumb)).toMatchObject({ _tag: "AssetNotFoundError" })

      // SVG is an image the thumbnailer cannot decode, so it has no picture to offer either.
      const svgThumb = yield* fetchEffect(server, thumbPath(info.id, image.id))
      expect(svgThumb.status).toBe(404)
      expect(yield* jsonOf(svgThumb)).toMatchObject({ _tag: "AssetNotFoundError" })

      // Nothing was produced, so `If-None-Match: *` must not claim that something was.
      const svgAny = yield* fetchEffect(server, thumbPath(info.id, image.id), {
        headers: { "if-none-match": "*" },
      })
      expect(svgAny.status).toBe(404)
      expect(yield* jsonOf(svgAny)).toMatchObject({ _tag: "AssetNotFoundError" })

      const staged = yield* seed(server.client, server.directory, [
        {
          id: "msg_b",
          type: "user",
          text: "Look",
          files: [{ data: base64(pngImage(600, 300, 255)), mime: "image/png", source: inline, name: "shot.png" }],
          time: created,
        },
      ])
      const stagedThumb = thumbPath(staged.id, "msg_b:file:0")
      expect((yield* fetchEffect(server, stagedThumb)).status).toBe(200)
      const stagedDatabase = new Database(server.database)
      stagedDatabase.run("UPDATE session_v2 SET revert = ? WHERE id = ?", [
        JSON.stringify({ messageID: "msg_b" }),
        staged.id,
      ])
      stagedDatabase.close()
      const hidden = yield* fetchEffect(server, stagedThumb)
      expect(hidden.status).toBe(404)
      expect(yield* jsonOf(hidden)).toMatchObject({ _tag: "AssetNotFoundError" })

      const committed = yield* seed(server.client, server.directory, [
        {
          id: "msg_c",
          type: "user",
          text: "Look",
          files: [{ data: base64(pngImage(400, 200, 0)), mime: "image/png", source: inline, name: "clip.png" }],
          time: created,
        },
      ])
      yield* Effect.promise(() =>
        server.client.session.revert.stage({ sessionID: committed.id, messageID: "msg_c", files: false }),
      )
      yield* Effect.promise(() => server.client.session.revert.commit({ sessionID: committed.id }))
      yield* Effect.promise(async () => {
        const checks = new Database(server.database)
        const deadline = Date.now() + 10_000
        while (Date.now() < deadline) {
          const row = checks.query("SELECT count(*) AS count FROM session_message WHERE session_id = ?").get(
            committed.id,
          ) as { count: number }
          if (row.count === 0) break
          await new Promise((resolve) => setTimeout(resolve, 20))
        }
        checks.close()
      })
      const gone = yield* fetchEffect(server, thumbPath(committed.id, "msg_c:file:0"))
      expect(gone.status).toBe(404)
      expect(yield* jsonOf(gone)).toMatchObject({ _tag: "AssetNotFoundError" })

      yield* Effect.promise(() => fs.mkdir(path.join(root, "disabled"), { recursive: true }))
      const disabled = yield* start({ root: path.join(root, "disabled"), experimental: { session_asset: false } })
      const off = yield* fetchEffect(disabled, thumbPath(Session.ID.create(), "msg_a:file:0"))
      expect(off.status).toBe(503)
      expect(yield* jsonOf(off)).toMatchObject({ _tag: "ServiceUnavailableError" })
    })
  }),
)

it.live("authenticates thumbnails with a session asset ticket", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-tickets-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({
        root,
        password: "secret",
        experimental: { media_blob: true, session_asset: true },
      })
      const first = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Look",
          files: [
            { data: base64(pngImage(600, 300, 255)), mime: "image/png", source: inline, name: "shot.png" },
            { data: base64(pngImage(400, 200, 0)), mime: "image/png", source: inline, name: "other.png" },
          ],
          time: created,
        },
      ])
      const second = yield* seed(server.client, server.directory, [
        {
          id: "msg_b",
          type: "user",
          text: "Look",
          files: [{ data: base64(pngImage(400, 200, 0)), mime: "image/png", source: inline, name: "clip.png" }],
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: first.id }))
      const shot = findAsset(listed, "msg_a:file:0")
      const issued = yield* Effect.promise(() =>
        server.client.experimental.session.assetTicket({
          sessionID: first.id,
          assetIDs: ["msg_a:file:0", "msg_a:file:1"],
        }),
      )
      const ticket = issued.tickets["msg_a:file:0"] ?? ""
      const otherTicket = issued.tickets["msg_a:file:1"] ?? ""
      expect(ticket.length).toBeGreaterThan(0)
      expect(otherTicket.length).toBeGreaterThan(0)
      expect(ticket).not.toBe(otherTicket)
      expect(issued.expires ?? 0).toBeGreaterThan(Date.now())

      const target = thumbPath(first.id, "msg_a:file:0")
      const ticketed = yield* fetchEffect(server, `${target}?ticket=${encodeURIComponent(ticket)}`)
      expect(ticketed.status).toBe(200)
      expect(ticketed.headers.get("content-type")).toBe("image/jpeg")
      const ticketedBytes = yield* bytesOf(ticketed)
      expect(MediaProbe.probe(ticketedBytes)).toMatchObject({ width: 256, height: 256 })

      const head = yield* fetchEffect(server, `${target}?ticket=${encodeURIComponent(ticket)}`, {
        method: "HEAD",
      })
      expect(head.status).toBe(200)
      expect(head.headers.get("content-length")).toBe(String(ticketedBytes.length))
      expect((yield* bytesOf(head)).length).toBe(0)

      expect((yield* fetchEffect(server, target)).status).toBe(401)

      const otherTarget = thumbPath(first.id, "msg_a:file:1")
      expect(
        (yield* fetchEffect(server, `${otherTarget}?ticket=${encodeURIComponent(otherTicket)}`)).status,
      ).toBe(200)

      const config = { password: Option.some("secret"), username: "opencode" }
      const scope = {
        sessionID: first.id,
        assetID: "msg_a:file:0",
        representationKey: shot.key,
      }
      const expired =
        ServerAuth.issueSessionAssetTicket(
          config,
          scope,
          Date.now() - 2 * ServerAuth.SESSION_ASSET_TICKET_TTL_SECONDS * 1000,
        )?.ticket ?? ""
      const wrongRepresentation =
        ServerAuth.issueSessionAssetTicket(config, {
          ...scope,
          representationKey: `${scope.representationKey}:stale`,
        })?.ticket ?? ""
      const fileTicket = ServerAuth.issueFileTicket(config, "gpu:~/clip.mp4")?.ticket ?? ""
      const rejected = [
        // A ticket for another asset in the same session is rejected.
        `${target}?ticket=${encodeURIComponent(otherTicket)}`,
        // A ticket for another session is rejected, even for the same asset representation.
        `${thumbPath(second.id, "msg_b:file:0")}?ticket=${encodeURIComponent(ticket)}`,
        // A ticket bound to another representation of this asset is rejected.
        `${target}?ticket=${encodeURIComponent(wrongRepresentation)}`,
        `${target}?ticket=${encodeURIComponent(expired)}`,
        `${target}?ticket=${encodeURIComponent(`${ticket}x`)}`,
        `${target}?ticket=${encodeURIComponent(fileTicket)}`,
      ]
      for (const rejectedTarget of rejected) {
        const response = yield* fetchEffect(server, rejectedTarget)
        expect(response.status).toBe(401)
        expect(yield* jsonOf(response)).toMatchObject({ _tag: "UnauthorizedError" })
      }
    })
  }),
)

registerVideo("reports probed image, video and audio metadata in the asset list", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-probe-")).path
    yield* Effect.gen(function* () {
      const media = path.join(root, "media")
      yield* Effect.promise(() => fs.mkdir(media, { recursive: true }))
      const clip = yield* Effect.promise(() => makeVideo(media, "clip.mp4", "1.0"))
      const server = yield* start({ root, experimental: { session_asset: true } })
      yield* Effect.promise(() =>
        fs.mkdir(server.directory, { recursive: true }).then(() =>
          Promise.all([
            fs.writeFile(path.join(server.directory, "poster.png"), pngImage(600, 300, 255)),
            fs.writeFile(path.join(server.directory, "clip.mp4"), clip),
            fs.writeFile(path.join(server.directory, "beep.wav"), wavBytes(1000)),
          ]),
        ),
      )
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "assistant",
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Made `poster.png`, `clip.mp4` and `beep.wav`." }],
          finish: "stop",
          time: { created: 110, completed: 120 },
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const image = findNamed(listed, "poster.png")
      const video = findNamed(listed, "clip.mp4")
      const audio = findNamed(listed, "beep.wav")

      expect(image.size).toEqual({ width: 600, height: 300 })
      expect(image.durationMs).toBeUndefined()
      expect(video.size).toEqual({ width: 320, height: 180 })
      expect(video.durationMs).toBe(1000)
      expect(audio.durationMs).toBe(1000)
      expect(audio.size).toBeUndefined()
    })
  }),
)

it.live("returns 404 for a document thumbnail, blob-backed or on disk, even when If-None-Match asks for any", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-thumb-document-")).path
    yield* Effect.gen(function* () {
      const server = yield* start({ root, experimental: { media_blob: true, session_asset: true } })
      // A document's bytes are never decoded for a thumbnail, so its header is all these files need.
      const document = utf8.encode("%PDF-1.7\n% session asset thumbnail test\n")
      const report = path.join(server.directory, "reports", "report.pdf")
      yield* Effect.promise(async () => {
        await fs.mkdir(path.dirname(report), { recursive: true })
        await fs.writeFile(report, document)
      })
      const info = yield* seed(server.client, server.directory, [
        {
          id: "msg_a",
          type: "user",
          text: "Summarize this",
          files: [{ data: base64(document), mime: "application/pdf", source: inline, name: "quarterly.pdf" }],
          metadata: { attachments: [{ name: "report.pdf", mime: "application/pdf", path: report }] },
          time: created,
        },
      ])
      const listed = yield* Effect.promise(() => server.client.experimental.session.asset({ sessionID: info.id }))
      const blobPDF = findAsset(listed, "msg_a:file:0")
      const pathPDF = findAsset(listed, "msg_a:attachment:0")

      // One carries the bytes itself, the other names a file on disk.
      expect(blobPDF).toMatchObject({ type: "document", name: "quarterly.pdf" })
      expect(blobPDF.blobID).toMatch(/^blob_/)
      expect(blobPDF.path).toBeUndefined()
      expect(pathPDF).toMatchObject({ type: "document", name: "report.pdf", path: report })
      expect(pathPDF.blobID).toBeUndefined()

      for (const asset of [blobPDF, pathPDF]) {
        const thumb = yield* fetchEffect(server, thumbPath(info.id, asset.id))
        expect(thumb.status).toBe(404)
        expect(yield* jsonOf(thumb)).toMatchObject({ _tag: "AssetNotFoundError" })

        // A document has no picture, so `If-None-Match: *` must not claim that one exists either.
        const any = yield* fetchEffect(server, thumbPath(info.id, asset.id), {
          headers: { "if-none-match": "*" },
        })
        expect(any.status).toBe(404)
        expect(yield* jsonOf(any)).toMatchObject({ _tag: "AssetNotFoundError" })
      }
    })
  }),
)
