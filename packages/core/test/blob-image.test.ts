import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { crc32, deflateSync } from "node:zlib"
import { expect, spyOn } from "bun:test"
import { BlobImage } from "@opencode/core/blob-image"
import { BlobStore } from "@opencode/core/blob-store"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { sql } from "drizzle-orm"
import { Effect, Fiber, Stream } from "effect"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"
import { waitUntil } from "./lib/eventually"

const itWithPermissions = process.platform === "win32" || process.getuid?.() === 0 ? it.live.skip : it.live

type Pixel = (x: number, y: number) => readonly number[]

const chunk = (type: string, data: Uint8Array) => {
  const body = Buffer.concat([Buffer.from(type), data])
  const [length, sum] = [Buffer.alloc(4), Buffer.alloc(4)]
  length.writeUInt32BE(data.length)
  sum.writeUInt32BE(crc32(body))
  return Buffer.concat([length, body, sum])
}
/** Without `pixel`, a PNG that only says it is this large. */
const png = (width: number, height: number, pixel?: Pixel) => {
  const head = Buffer.alloc(13)
  head.writeUInt32BE(width, 0)
  head.writeUInt32BE(height, 4)
  head.set([8, 6], 8)
  const rows = pixel
    ? Array.from({ length: height }, (_, y) => [0, ...Array.from({ length: width }, (_, x) => pixel(x, y)).flat()])
    : [[0]]
  return Buffer.concat([
    Buffer.from("89504e470d0a1a0a", "hex"),
    chunk("IHDR", head),
    chunk("IDAT", deflateSync(Buffer.from(rows.flat()))),
    chunk("IEND", Buffer.alloc(0)),
  ])
}
const waves: Pixel = (x, y) => [(x * 3) % 256, (y * 5) % 256, (x ^ y) % 256, 255]
const random = (): Pixel => {
  let seed = 7
  return () => {
    seed = (seed * 48271) % 2147483647
    return [seed % 256, (seed >> 8) % 256, (seed >> 16) % 256, 255]
  }
}

/** A JPEG with EXIF that turns it by 90 degrees and says where it was taken. */
const taken = async (image: Uint8Array) => {
  const jpeg = Buffer.from(await new Bun.Image(image).jpeg({ quality: 90 }).bytes())
  const data = Buffer.concat([
    Buffer.from("Exif\0\0"),
    Buffer.from("49492a00080000000100120103000100000006000000" + "00000000", "hex"),
    Buffer.from("GPS 52.3676 N 4.9041 E"),
  ])
  const length = Buffer.alloc(2)
  length.writeUInt16BE(data.length + 2)
  return Buffer.concat([jpeg.subarray(0, 2), Buffer.from("ffe1", "hex"), length, data, jpeg.subarray(2)])
}

const app = (dir: string, cacheBytes?: number) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, BlobStore.node, BlobImage.node]), [
    Database.node.replace(Database.configured({ path: path.join(dir, "opencode.db") })),
    Global.node.replace(Global.layerWith({ data: path.join(dir, "data"), cache: path.join(dir, "cache") })),
    BlobImage.node.replace(BlobImage.configured({ cacheBytes })),
  ])
const temporary = tmpdirScoped("opencode-blob-image-").pipe(Effect.map((dir) => dir.path))

const keep = Effect.fnUntraced(function* (data: Uint8Array) {
  yield* BlobStore.Service.use((store) => store.write(Stream.succeed(data)))
  return BlobStore.Hash.make(createHash("sha256").update(data).digest("hex"))
})
const variant = (hash: BlobStore.Hash, name: BlobImage.Variant) =>
  BlobImage.Service.use((images) => images.variant(hash, name))
const made = Effect.fnUntraced(function* (hash: BlobStore.Hash, name: BlobImage.Variant) {
  const bytes = yield* variant(hash, name)
  if (typeof bytes === "string") throw new Error(bytes)
  return { bytes, ...(yield* Effect.promise(() => new Bun.Image(bytes).metadata())) }
})

it.live("scales an image down in its proportions, never up, within each byte cap", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      const wide = yield* keep(png(1000, 500, waves))
      expect(yield* made(wide, "320w")).toMatchObject({ format: "webp", width: 320, height: 160 })
      expect(yield* made(wide, "640w")).toMatchObject({ width: 640, height: 320 })
      expect(yield* made(wide, "1280w")).toMatchObject({ width: 1000, height: 500 })
      // As a page captured from top to bottom.
      expect(yield* made(yield* keep(png(200, 4000, waves)), "320w")).toMatchObject({ width: 64, height: 1280 })
      // What compresses badly loses quality first, and then size.
      const noise = yield* keep(png(900, 900, random()))
      for (const [name, { width, bytes }] of Object.entries(BlobImage.Variants)) {
        const found = yield* made(noise, name as BlobImage.Variant)
        expect(found.bytes.length).toBeLessThanOrEqual(bytes)
        expect(found.width).toBeLessThanOrEqual(width)
      }
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

it.live("gives a reason, never the original, when there is no variant", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      // The second answer is the one that was kept.
      const reason = Effect.fnUntraced(function* (data: Uint8Array) {
        const hash = yield* keep(data)
        return [yield* variant(hash, "320w"), yield* variant(hash, "320w")]
      })
      const rough = yield* Effect.promise(() => new Bun.Image(png(300, 300, waves)).webp({ quality: 5 }).bytes())
      expect(yield* reason(rough)).toEqual(["original_smaller", "original_smaller"])
      expect(yield* reason(Buffer.from("<svg/>"))).toEqual(["undecodable", "undecodable"])
      expect(yield* reason(rough.subarray(0, 60))).toEqual(["undecodable", "undecodable"])
      // A few bytes that say they are 900 million pixels.
      expect(yield* reason(png(30_000, 30_000))).toEqual(["too_large", "too_large"])
      // A truncated cache file (such as an un-fsynced write before a crash) is rebuilt, not served as WebP.
      const good = yield* keep(png(400, 200, waves))
      const entry = path.join(dir, "cache", "blob-image", `${good}-320w-${BlobImage.Version}`)
      yield* Effect.promise(() => fs.writeFile(entry, new Uint8Array(0)))
      expect(yield* made(good, "320w")).toMatchObject({ format: "webp", width: 320, height: 160 })
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

it.live("turns a photo upright and drops its metadata", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      const photo = yield* Effect.promise(() => taken(png(800, 400, waves)))
      expect(photo.includes("GPS 52.3676")).toBe(true)
      const hash = yield* keep(photo)
      const found = yield* made(hash, "320w")
      expect(found).toMatchObject({ width: 320, height: 640 })
      for (const text of ["GPS", "Exif", "EXIF", "XMP "]) expect(Buffer.from(found.bytes).includes(text)).toBe(false)
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

it.live("makes a variant once for concurrent requests and keeps it across restarts", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    const encoded = spyOn(Bun.Image.prototype, "webp")
    yield* Effect.addFinalizer(() => Effect.sync(() => encoded.mockRestore()))
    const image = png(700, 700, waves)
    const ask = Effect.gen(function* () {
      const hash = yield* keep(image)
      encoded.mockClear()
      const [first, ...others] = yield* Effect.forEach(Array.from({ length: 100 }), () =>
        Effect.forkChild(variant(hash, "640w")),
      )
      yield* Effect.sleep(1)
      // Whoever asked first can leave.
      yield* Fiber.interrupt(first!)
      const found = yield* Effect.forEach(others, (fiber) => Fiber.join(fiber))
      expect(found.every((bytes) => typeof bytes !== "string")).toBe(true)
      return encoded.mock.calls.length
    })
    expect(yield* ask.pipe(Effect.provide(app(dir)))).toBe(1)
    expect(yield* ask.pipe(Effect.provide(app(dir)))).toBe(0)
  }).pipe(Effect.scoped),
)

it.live("fails as busy when too many variants are waiting, but not for one already made", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      const ready = yield* keep(png(50, 50, waves))
      expect(typeof (yield* variant(ready, "320w"))).toBe("object")
      const hashes = yield* Effect.forEach(Array.from({ length: 70 }).keys(), (index) =>
        keep(png(40, 40, (x, y) => waves(x + index, y))),
      )
      const gate = Promise.withResolvers<Uint8Array>()
      const encoded = spyOn(Bun.Image.prototype, "webp").mockImplementation(
        () => ({ bytes: () => gate.promise }) as never,
      )
      yield* Effect.addFinalizer(() => Effect.sync(() => encoded.mockRestore()))
      const busy: unknown[] = []
      const fibers = yield* Effect.forEach(hashes, (hash) =>
        variant(hash, "320w").pipe(
          Effect.tapError((error) => Effect.sync(() => busy.push(error))),
          Effect.exit,
          Effect.forkChild,
        ),
      )
      yield* waitUntil(Effect.sync(() => busy.length >= 6))
      expect(typeof (yield* variant(ready, "320w"))).toBe("object")
      gate.resolve(new Uint8Array(40))
      const exits = yield* Effect.forEach(fibers, (fiber) => Fiber.join(fiber))
      expect(exits.filter((exit) => exit._tag === "Failure")).toHaveLength(6)
      encoded.mockRestore()
      expect(typeof (yield* variant(hashes.at(-1)!, "320w"))).toBe("object")
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

it.live("ends a request that arrives once its server has stopped", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    const hash = BlobStore.Hash.make("a".repeat(64))
    const images = yield* BlobImage.Service.pipe(Effect.provide(app(dir)))
    // The second would wait for the first if that were still wanted.
    for (const _ of [1, 2]) {
      const exit = yield* images.variant(hash, "320w").pipe(Effect.exit, Effect.timeoutOption(2000))
      expect(exit).toMatchObject({ _tag: "Some", value: { _tag: "Failure" } })
    }
  }).pipe(Effect.scoped),
)

it.live("refuses an image from before the blob store that is too large without reading it", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      const { db } = yield* Database.Service
      const hash = BlobStore.Hash.make("b".repeat(64))
      yield* db
        .run(
          sql`INSERT INTO blob (hash, mime, bytes, data, time_created) VALUES (${hash}, 'image/png', 1, zeroblob(${64 * 1024 * 1024 + 1}), 1)`,
        )
        .pipe(Effect.orDie)
      expect(yield* variant(hash, "320w")).toBe("too_large")
      const empty = BlobStore.Hash.make("c".repeat(64))
      yield* db
        .run(sql`INSERT INTO blob (hash, mime, bytes, data, time_created) VALUES (${empty}, 'image/png', 0, X'', 1)`)
        .pipe(Effect.orDie)
      expect(yield* variant(empty, "320w")).toBe("undecodable")
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

itWithPermissions("does not remember a failure to read the original", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    yield* Effect.gen(function* () {
      const hash = yield* keep(png(400, 400, waves))
      const file = yield* BlobStore.Service.use((store) => Effect.succeed(store.path(hash)))
      yield* Effect.promise(() => fs.chmod(file, 0))
      yield* Effect.addFinalizer(() => Effect.promise(() => fs.chmod(file, 0o400)))
      expect((yield* Effect.exit(variant(hash, "320w")))._tag).toBe("Failure")
      yield* Effect.promise(() => fs.chmod(file, 0o400))
      expect(yield* made(hash, "320w")).toMatchObject({ width: 320 })
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)

it.live("drops the least recently used variants over the limit, and those of deleted images", () =>
  Effect.gen(function* () {
    const dir = yield* temporary
    const names = Effect.promise(async () =>
      (await fs.readdir(path.join(dir, "cache", "blob-image"))).map((name) => BlobStore.Hash.make(name.slice(0, 64))),
    )
    yield* Effect.gen(function* () {
      const hashes = yield* Effect.forEach([1, 2, 3, 4, 5, 6, 7, 8], (index) =>
        keep(png(300, 300, (x, y) => waves(x * index, y))),
      )
      for (const hash of hashes) {
        yield* variant(hash, "320w")
        yield* Effect.sleep(15)
      }
      yield* variant(hashes.at(-1)!, "320w")
      yield* waitUntil(names.pipe(Effect.map((kept) => !kept.includes(hashes[0]!))))
      expect(yield* names).toContain(hashes.at(-1)!)
    }).pipe(Effect.provide(app(dir, 40_000)))
    yield* Effect.gen(function* () {
      const { db } = yield* Database.Service
      const [hash] = yield* names
      yield* db.run(sql`DELETE FROM blob_v2 WHERE hash = ${hash}`).pipe(Effect.orDie)
      // The first one of a process starts a sweep.
      yield* variant(yield* keep(png(50, 50, waves)), "320w")
      yield* waitUntil(names.pipe(Effect.map((kept) => !kept.includes(hash!))))
    }).pipe(Effect.provide(app(dir)))
  }).pipe(Effect.scoped),
)
