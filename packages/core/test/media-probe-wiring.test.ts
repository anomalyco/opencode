import { describe, expect } from "bun:test"
import photon from "@silvia-odwyer/photon-node"
import { eq } from "drizzle-orm"
import { Effect, Layer, Stream } from "effect"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { DecodeError } from "@opencode/core/image"
import { Photon } from "@opencode/core/image/photon"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Machines } from "@opencode/core/machine/machines"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionAsset } from "@opencode/core/session/asset"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { MediaProbe } from "@opencode/util/media-probe"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { promptLocationNode } from "./fixture/prompt-location"
import { globalProjectNode } from "./lib/project"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it, testEffect } from "./lib/effect"

const raw = (...values: number[]) => new Uint8Array(values)

const ascii = (text: string) => new Uint8Array([...text].map((character) => character.charCodeAt(0)))

const concat = (...parts: Uint8Array[]) => {
  const result = new Uint8Array(parts.reduce((size, part) => size + part.byteLength, 0))
  let at = 0
  for (const part of parts) {
    result.set(part, at)
    at += part.byteLength
  }
  return result
}

const be16 = (value: number) => raw((value >>> 8) & 0xff, value & 0xff)
const le16 = (value: number) => raw(value & 0xff, (value >>> 8) & 0xff)
const be32 = (value: number) => raw((value >>> 24) & 0xff, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff)
const le32 = (value: number) => raw(value & 0xff, (value >>> 8) & 0xff, (value >>> 16) & 0xff, (value >>> 24) & 0xff)

const box = (type: string, ...payload: Uint8Array[]) => {
  const content = concat(...payload)
  return concat(be32(content.byteLength + 8), ascii(type), content)
}

const png = (width: number, height: number) =>
  concat(
    raw(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a),
    be32(13),
    ascii("IHDR"),
    be32(width),
    be32(height),
    raw(8, 2, 0, 0, 0),
  )

const jpegSegment = (marker: number, payload: Uint8Array) =>
  concat(raw(0xff, marker), be16(payload.byteLength + 2), payload)

const jpegSof = (marker: number, width: number, height: number) =>
  jpegSegment(marker, concat(raw(8), be16(height), be16(width), raw(3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0)))

const jpegExif = (orientation: number) => {
  const tiff = concat(
    ascii("II"),
    le16(42),
    le32(8),
    le16(1),
    le16(0x0112),
    le16(3),
    le32(1),
    le16(orientation),
    raw(0, 0),
    le32(0),
  )
  return jpegSegment(0xe1, concat(ascii("Exif\0\0"), tiff))
}

const jpeg = (...parts: Uint8Array[]) => concat(raw(0xff, 0xd8), ...parts, raw(0xff, 0xd9))

const ftyp = (brand: string, ...compatible: string[]) =>
  box("ftyp", ascii(brand), be32(0), ...compatible.map(ascii))

const mvhd = (timescale: number, duration: number) =>
  box("mvhd", raw(0, 0, 0, 0), be32(0), be32(0), be32(timescale), be32(duration), new Uint8Array(80))

const identity = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000]

const tkhd = (width: number, height: number) =>
  box(
    "tkhd",
    raw(0, 0, 0, 7),
    be32(0),
    be32(0),
    be32(1),
    be32(0),
    be32(0),
    be32(0),
    be32(0),
    be16(0),
    be16(0),
    be16(0),
    be16(0),
    ...identity.map(be32),
    be32(width * 65536),
    be32(height * 65536),
  )

const mp4 = (...boxes: Uint8Array[]) => concat(ftyp("isom", "isom"), ...boxes)

// An MP4 whose moov box ends the file, past a 160 KiB mdat, so only a tail read finds its size.
const tailMoovMp4 = (width: number, height: number, durationMs: number) =>
  mp4(box("mdat", new Uint8Array(160 * 1024).fill(7)), box("moov", mvhd(1000, durationMs), box("trak", tkhd(width, height))))

const wav = (channels: number, sampleRate: number, bits: number, dataSize: number) =>
  concat(
    ascii("RIFF"),
    le32(36 + dataSize),
    ascii("WAVE"),
    ascii("fmt "),
    le32(16),
    le16(1),
    le16(channels),
    le32(sampleRate),
    le32((sampleRate * channels * bits) / 8),
    le16((channels * bits) / 8),
    le16(bits),
    ascii("data"),
    le32(dataSize),
  )

const reply = (text: string) =>
  JSON.stringify({
    time: { created: 110, completed: 120 },
    agent: "build",
    model: { providerID: "test", id: "test" },
    content: [{ type: "text", text }],
    finish: "stop",
  })

describe("BlobStore media probing", () => {
  const app = (dir: string) =>
    AppNodeBuilder.build(LayerNode.group([BlobStore.node, Database.node]), [
      Global.node.replace(Global.layerWith({ data: `${dir}/data`, config: `${dir}/config` })),
    ])

  it.effect("stores the size and duration its header, or its tail, carries", () =>
    Effect.gen(function* () {
      const dir = (yield* tmpdirScoped("opencode-media-probe-")).path
      yield* Effect.gen(function* () {
        const blobs = yield* BlobStore.Service
        const picture = yield* blobs.write(Stream.make(png(600, 300)), { name: "picture.png" })
        expect(yield* blobs.get(picture.id)).toMatchObject({
          type: "image",
          mime: "image/png",
          size: { width: 600, height: 300 },
        })

        const rotated = yield* blobs.write(Stream.make(jpeg(jpegExif(6), jpegSof(0xc0, 400, 300))), {
          name: "rotated.jpg",
        })
        expect(yield* blobs.get(rotated.id)).toMatchObject({
          type: "image",
          mime: "image/jpeg",
          size: { width: 300, height: 400 },
        })

        const head = yield* blobs.write(
          Stream.make(mp4(box("moov", mvhd(1000, 5000), box("trak", tkhd(1920, 1080))))),
          { name: "head.mp4" },
        )
        expect(yield* blobs.get(head.id)).toMatchObject({
          type: "video",
          mime: "video/mp4",
          size: { width: 1920, height: 1080 },
          durationMs: 5000,
        })

        const tail = tailMoovMp4(640, 480, 4000)
        expect(tail.byteLength).toBeGreaterThan(MediaProbe.PROBE_HEAD_BYTES)
        expect(MediaProbe.needsTail(tail.subarray(0, MediaProbe.PROBE_HEAD_BYTES), "video/mp4")).toBe(true)
        const trailing = yield* blobs.write(Stream.make(tail), { name: "tail.mp4" })
        expect(yield* blobs.get(trailing.id)).toMatchObject({
          type: "video",
          mime: "video/mp4",
          size: { width: 640, height: 480 },
          durationMs: 4000,
        })

        const sound = yield* blobs.write(Stream.make(wav(2, 44100, 16, 176400)), { name: "sound.wav" })
        expect(yield* blobs.get(sound.id)).toMatchObject({ type: "audio", mime: "audio/wav", durationMs: 1000 })
      }).pipe(Effect.provide(app(dir)))
    }),
  )
})

const sandboxes = new Map<string, Environment.Interface>()
const reads = new Map<string, Array<{ path: string; offset: number; length: number }>>()
const directory = "/p"

// A memory sandbox that records every file read, so a test can see how much a probe pulled.
const sandbox = (id: string, options?: Environment.Options) => {
  const environment = Environment.make(Environment.ID.make(id), Environment.makeMemoryDriver(), options)
  const recorded: Array<{ path: string; offset: number; length: number }> = []
  reads.set(id, recorded)
  const files = environment.files
  const wrapped = {
    ...environment,
    files: {
      ...files,
      read: (path, range) => {
        recorded.push({ path, offset: range?.offset ?? 0, length: range?.length ?? 0 })
        return files.read(path, range)
      },
    },
  } satisfies Environment.Interface
  sandboxes.set(id, wrapped)
  return wrapped
}

const environments = Environments.Service.of({
  get: (id) => Effect.succeed(sandboxes.get(id)!),
  lookup: (id) => Effect.fail(new Machines.NotFound({ machine: id })),
  has: (id) => Effect.succeed(sandboxes.has(id)),
  availability: () => Effect.succeed({ _tag: "Ready" as const }),
})

const assetIt = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      Session.node,
      SessionAsset.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Project.node.replace(globalProjectNode),
      LocationServiceMap.node.replace(promptLocationNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      Environments.node.replace(Layer.succeed(Environments.Service, environments)),
      Database.node.replace(
        Database.configuredClient(Layer.suspend(() => sqliteLayer({ storage: makeDurableObjectStorage() }))),
      ),
    ],
  ),
)

/** A session whose one message is `data`, in its own sandbox. */
const seed = (id: string, data: string, type: "user" | "assistant", options?: Environment.Options) =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const db = (yield* Database.Service).db
    const environment = sandbox(id, options)
    const session = yield* sessions.create({ location: Location.Ref.make({ directory: AbsolutePath.make(directory) }) })
    yield* db
      .update(SessionTable)
      .set({ workspace_id: Workspace.ID.make(id) })
      .where(eq(SessionTable.id, session.id))
      .run()
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.make(`msg_${id}`),
        session_id: session.id,
        type,
        seq: 100,
        time_created: 100,
        time_updated: 100,
        data: JSON.parse(data),
      })
      .run()
    return { session, environment }
  })

describe("SessionAsset media probing", () => {
  assetIt.effect("probes local files a reply names and keeps their size and duration", () =>
    Effect.gen(function* () {
      const clip = tailMoovMp4(640, 480, 4000)
      const seeded = yield* seed("wrk_local", reply("Rendered `picture.png`, `clip.mp4`, and `sound.wav`"), "assistant", {
        local: true,
      })
      yield* seeded.environment.files.mkdir(directory)
      yield* seeded.environment.files.write("/p/picture.png", png(600, 300))
      yield* seeded.environment.files.write("/p/clip.mp4", clip)
      yield* seeded.environment.files.write("/p/sound.wav", wav(2, 44100, 16, 176400))

      const assets = yield* SessionAsset.Service
      const page = yield* assets.list(seeded.session, { limit: 100 })
      expect(
        page.data.map((asset) => ({ key: asset.key, mime: asset.mime, size: asset.size, durationMs: asset.durationMs })),
      ).toEqual([
        {
          key: "file:wrk_local:/p/picture.png",
          mime: "image/png",
          size: { width: 600, height: 300 },
          durationMs: undefined,
        },
        {
          key: "file:wrk_local:/p/clip.mp4",
          mime: "video/mp4",
          size: { width: 640, height: 480 },
          durationMs: 4000,
        },
        {
          key: "file:wrk_local:/p/sound.wav",
          mime: "audio/wav",
          size: undefined,
          durationMs: 1000,
        },
      ])

      const listed = page.data.find((asset) => asset.name === "clip.mp4")!
      expect(yield* assets.get(seeded.session, listed.id)).toEqual(listed)
      // A local file is read for its head and, since the moov box ends it, for its tail too.
      expect(reads.get("wrk_local")!.filter((read) => read.path === "/p/clip.mp4")).toEqual([
        { path: "/p/clip.mp4", offset: 0, length: MediaProbe.PROBE_HEAD_BYTES },
        {
          path: "/p/clip.mp4",
          offset: clip.byteLength - MediaProbe.PROBE_TAIL_BYTES,
          length: MediaProbe.PROBE_TAIL_BYTES,
        },
      ])
    }),
  )

  assetIt.effect("leaves a local document unprobed, so indexing it reads nothing", () =>
    Effect.gen(function* () {
      const seeded = yield* seed("wrk_document", reply("Wrote `report.pdf`"), "assistant", { local: true })
      yield* seeded.environment.files.mkdir(directory)
      yield* seeded.environment.files.write("/p/report.pdf", ascii("%PDF-1.7\n%test\n"))

      const page = yield* (yield* SessionAsset.Service).list(seeded.session)
      expect(
        page.data.map((asset) => ({
          key: asset.key,
          type: asset.type,
          mime: asset.mime,
          name: asset.name,
          size: asset.size,
          durationMs: asset.durationMs,
        })),
      ).toEqual([
        {
          key: "file:wrk_document:/p/report.pdf",
          type: "document",
          mime: "application/pdf",
          name: "report.pdf",
          size: undefined,
          durationMs: undefined,
        },
      ])
      // A document has no dimensions, so it is only stat'ed: not one read of its head or tail.
      expect(reads.get("wrk_document")!.filter((read) => read.path === "/p/report.pdf")).toEqual([])
    }),
  )

  assetIt.effect("probes inline user bytes and tool data URIs that no blob row holds", () =>
    Effect.gen(function* () {
      const image = Buffer.from(png(600, 300))
      const inline = image.toString("base64")
      const assets = yield* SessionAsset.Service

      const user = yield* seed(
        "wrk_inline",
        JSON.stringify({
          text: "Look",
          files: [{ data: inline, mime: "image/png", source: { type: "inline" } }],
          time: { created: 100 },
        }),
        "user",
      )
      const [attached] = (yield* assets.list(user.session)).data
      expect(attached).toMatchObject({
        type: "image",
        mime: "image/png",
        size: { width: 600, height: 300 },
        bytes: image.byteLength,
        blobID: undefined,
      })
      expect(attached!.key.startsWith("sha256:")).toBe(true)
      expect(yield* assets.get(user.session, attached!.id)).toEqual(attached)

      const tool = yield* seed(
        "wrk_data",
        JSON.stringify({
          time: { created: 110, completed: 120 },
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [
            {
              type: "tool",
              id: "call_1",
              name: "read",
              state: {
                status: "completed",
                input: {},
                content: [
                  { type: "file", uri: `data:image/png;base64,${inline}`, mime: "image/png", name: "dot.png" },
                ],
              },
              time: { created: 110 },
            },
          ],
          finish: "stop",
        }),
        "assistant",
      )
      const [fromUri] = (yield* assets.list(tool.session)).data
      expect(fromUri).toMatchObject({
        type: "image",
        mime: "image/png",
        size: { width: 600, height: 300 },
        bytes: image.byteLength,
        blobID: undefined,
      })
    }),
  )

  assetIt.effect("reads at most the head of a large file on a remote environment", () =>
    Effect.gen(function* () {
      const clip = tailMoovMp4(640, 480, 4000)
      expect(clip.byteLength).toBeGreaterThan(MediaProbe.PROBE_HEAD_BYTES)
      const seeded = yield* seed("wrk_remote", reply("Rendered `picture.png` and `clip.mp4`"), "assistant")
      yield* seeded.environment.files.mkdir(directory)
      yield* seeded.environment.files.write("/p/picture.png", png(600, 300))
      yield* seeded.environment.files.write("/p/clip.mp4", clip)

      const page = yield* (yield* SessionAsset.Service).list(seeded.session)
      const listed = page.data.find((asset) => asset.name === "clip.mp4")!
      // The size lives in the tail, which a remote file never gets read for.
      expect(listed.bytes).toBe(clip.byteLength)
      expect(listed.size).toBeUndefined()
      expect(listed.durationMs).toBeUndefined()
      expect(page.data.find((asset) => asset.name === "picture.png")!.size).toEqual({ width: 600, height: 300 })

      const recorded = reads.get("wrk_remote")!
      expect(recorded.every((read) => read.length <= MediaProbe.PROBE_HEAD_BYTES)).toBe(true)
      expect(recorded.filter((read) => read.path === "/p/clip.mp4")).toEqual([
        { path: "/p/clip.mp4", offset: 0, length: MediaProbe.PROBE_HEAD_BYTES },
      ])
    }),
  )
})

// A PNG photon can decode, from the pixels it is made of.
const imageBytes = (width: number, height: number, pixel: (x: number, y: number) => [number, number, number, number]) => {
  const pixels = new Uint8Array(width * height * 4)
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) pixels.set(pixel(x, y), (y * width + x) * 4)
  const source = new photon.PhotonImage(pixels, width, height)
  try {
    return source.get_bytes()
  } finally {
    source.free()
  }
}

const opaque = (x: number, y: number): [number, number, number, number] => [(x * 7) & 255, (y * 3) & 255, (x * y) & 255, 255]

// Red on the left, green in the middle, blue on the right: a centered crop of 600x300 keeps only the green.
const bands = (x: number): [number, number, number, number] =>
  x < 100 ? [255, 0, 0, 255] : x > 500 ? [0, 0, 255, 255] : [0, 255, 0, 255]

describe("Photon.thumb", () => {
  it.live("cover center-crops a rectangular image to a square", () =>
    Effect.gen(function* () {
      const result = yield* Photon.thumb("wide.png", imageBytes(600, 300, bands), { width: 256, fit: "cover" })
      expect(result.mime).toBe("image/jpeg")
      expect(MediaProbe.probe(result.bytes, { mime: result.mime })).toEqual({ width: 256, height: 256 })

      const decoded = photon.PhotonImage.new_from_byteslice(result.bytes)
      try {
        const pixels = decoded.get_raw_pixels()
        const width = decoded.get_width()
        const green = (x: number, y: number) => {
          const at = (y * width + x) * 4
          expect(pixels[at]).toBeLessThan(60)
          expect(pixels[at + 1]).toBeGreaterThan(200)
          expect(pixels[at + 2]).toBeLessThan(60)
        }
        green(0, 0)
        green(width - 1, 0)
        green(0, decoded.get_height() - 1)
        green(width - 1, decoded.get_height() - 1)
      } finally {
        decoded.free()
      }
    }),
  )

  it.live("contain keeps the aspect ratio and never upscales", () =>
    Effect.gen(function* () {
      const wide = yield* Photon.thumb("wide.png", imageBytes(600, 300, opaque), { width: 256, fit: "contain" })
      expect(MediaProbe.probe(wide.bytes, { mime: wide.mime })).toEqual({ width: 256, height: 128 })

      const small = yield* Photon.thumb("small.png", imageBytes(64, 32, opaque), { width: 256, fit: "contain" })
      expect(MediaProbe.probe(small.bytes, { mime: small.mime })).toEqual({ width: 64, height: 32 })
    }),
  )

  it.live("keeps transparency as PNG and encodes opaque images as JPEG", () =>
    Effect.gen(function* () {
      const transparent = yield* Photon.thumb("alpha.png", imageBytes(600, 300, (x) => [x & 255, 128, 64, x < 300 ? 255 : 0]), {
        width: 256,
        fit: "cover",
      })
      expect(transparent.mime).toBe("image/png")
      expect(MediaProbe.probe(transparent.bytes, { mime: transparent.mime })).toEqual({ width: 256, height: 256 })

      const solid = yield* Photon.thumb("solid.png", imageBytes(600, 300, opaque), { width: 256, fit: "cover" })
      expect(solid.mime).toBe("image/jpeg")
    }),
  )

  it.live("reports DecodeError for empty and corrupt bytes", () =>
    Effect.gen(function* () {
      const empty = yield* Photon.thumb("empty.png", new Uint8Array(), { width: 256, fit: "cover" }).pipe(Effect.flip)
      expect(empty).toBeInstanceOf(DecodeError)
      const corrupt = yield* Photon.thumb("corrupt.png", Uint8Array.of(0xff, 0xd8, 1, 2, 3), {
        width: 256,
        fit: "cover",
      }).pipe(Effect.flip)
      expect(corrupt).toBeInstanceOf(DecodeError)
    }),
  )
})
