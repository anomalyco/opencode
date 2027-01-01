import { describe, expect } from "bun:test"
import { NodeFileSystem } from "@effect/platform-node"
import { Effect, Ref, Schema } from "effect"
import { FileSystem } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, AIError, Media, Message, ToolCallPart, MediaPart } from "../src/effect.js"
import { OpenAI } from "../src/providers/openai.js"
import { compileRequest } from "../src/route/client.js"
import { RequestExecutor } from "../src/route/executor.js"
import { fileMediaType, mediaTypeExtension } from "../src/utils/media-type.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, scriptedResponses } from "./lib/http.js"

const PNG = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0])
const JPEG = Uint8Array.from([0xff, 0xd8, 0xff, 0xe0, 0, 0])
const GIF = Uint8Array.from([0x47, 0x49, 0x46, 0x38, 0x39, 0x61])
const WEBP = Uint8Array.from([0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50])
const PDF = Uint8Array.from([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31])

describe("Media", () => {
  it.effect("round-trips every source through Media.from(asset.source)", () =>
    Effect.sync(() => {
      const assets = [
        Media.bytes(PNG),
        Media.base64("AQID", "image/png"),
        Media.url("https://example.test/a.png", { mediaType: "image/png", expiresAt: 123, headers: { a: "b" } }),
        Media.ref("openai", "file_123", "image/webp"),
      ]
      for (const asset of assets) {
        const copy = Media.from(asset.source)
        expect(copy.source).toEqual(asset.source)
        expect(copy.mediaType).toBe(asset.mediaType)
        expect(copy.kind).toBe(asset.kind)
        expect(copy.expiresAt).toBe(asset.expiresAt)
      }
      expect(assets.map((asset) => asset.kind)).toEqual(["image", "image", "image", "image"])
      expect(Media.url("https://example.test/unknown").mediaType).toBe("application/octet-stream")
      expect(Media.url("https://example.test/unknown").kind).toBe("other")
      expect(Media.base64("AQID", "application/pdf").kind).toBe("document")
      expect(Media.base64("AQID", "video/mp4").kind).toBe("video")
      expect(Media.base64("AQID", "audio/wav").kind).toBe("audio")
    }),
  )

  it.effect("rejects local file references as request errors without breaking construction or decoding", () =>
    Effect.gen(function* () {
      const model = OpenAI.openai({ apiKey: "test" }).model("video-model")
      const restored = yield* Schema.decodeUnknownEffect(Media.AssetSchema)({
        source: { type: "url", url: " FILE:/C:/clips/video.mp4", mediaType: "video/mp4" },
      })
      for (const asset of [
        Media.url("file:///Users/example/clip.mp4", { mediaType: "video/mp4" }),
        Media.ref("openai", "file:///Users/example/clip.mp4", "video/mp4"),
        restored,
      ]) {
        const error = yield* compileRequest(ai.request({ model, prompt: [MediaPart.make(asset)] })).pipe(Effect.flip)
        expect(error.reason._tag).toBe("InvalidRequest")
        expect(error.message).toContain("ai.media.file(path)")
      }
      const error = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "read", name: "read", input: {} })]),
            Message.tool({
              id: "read",
              name: "read",
              resultType: "content",
              result: [{ type: "file", uri: "file:///Users/example/clip.mp4", mime: "video/mp4" }],
            }),
          ],
        }),
      ).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.message).toContain("ai.media.file(path)")
      expect(Media.ref("google", "gs://bucket/clip.mp4").source).toMatchObject({ id: "gs://bucket/clip.mp4" })
      expect(Media.url("https://example.test/clip.mp4").source).toMatchObject({
        url: "https://example.test/clip.mp4",
      })
    }),
  )

  it.effect("parses data URLs and rejects malformed ones", () =>
    Effect.sync(() => {
      const asset = Media.fromDataUrl("data:image/jpeg;base64,/9j/")
      expect(asset.source).toEqual({ type: "base64", data: "/9j/", mediaType: "image/jpeg" })
      expect(asset.mediaType).toBe("image/jpeg")
      expect(Media.fromDataUrl("data:text/plain;charset=utf-8;base64,aGk=").source).toEqual({
        type: "base64",
        data: "aGk=",
        mediaType: "text/plain",
      })
      expect(() => Media.fromDataUrl("https://example.test/a.png")).toThrow(
        "Media data URLs must contain a MIME type and base64 data",
      )
      expect(() => Media.fromDataUrl("data:image/png,rawtext")).toThrow()
    }),
  )

  it.effect("detects media types from magic bytes", () =>
    Effect.sync(() => {
      expect(Media.detectMediaType(PNG)).toBe("image/png")
      expect(Media.detectMediaType(JPEG)).toBe("image/jpeg")
      expect(Media.detectMediaType(GIF)).toBe("image/gif")
      expect(Media.detectMediaType(new TextEncoder().encode("GIF87a"))).toBe("image/gif")
      expect(Media.detectMediaType(new TextEncoder().encode("GIF8 is text"))).toBeUndefined()
      expect(Media.detectMediaType(WEBP)).toBe("image/webp")
      expect(Media.detectMediaType(PDF)).toBe("application/pdf")
      expect(Media.detectMediaType(new TextEncoder().encode("%PDF is text"))).toBeUndefined()
      expect(Media.detectMediaType(Uint8Array.from([1, 2, 3]))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode("ID3\x04"))).toBe("audio/mpeg")
      expect(Media.detectMediaType(Uint8Array.from([0xff, 0xfb, 0x90, 0x64]))).toBe("audio/mpeg")
      expect(Media.detectMediaType(Uint8Array.from([0xff, 0xf3, 0x90, 0x64]))).toBe("audio/mpeg")
      expect(Media.detectMediaType(Uint8Array.from([0xff, 0xf1, 0x50, 0x80]))).toBe("audio/aac")
      expect(Media.detectMediaType(new TextEncoder().encode("RIFF\0\0\0\0WAVEfmt "))).toBe("audio/wav")
      expect(Media.detectMediaType(new TextEncoder().encode("OggS\0\x02"))).toBe("audio/ogg")
      expect(Media.detectMediaType(new TextEncoder().encode("fLaC\0\0\0\x22"))).toBe("audio/flac")
      expect(Media.detectMediaType(Uint8Array.from([0x66, 0x4c, 0x61, 0x43, 0x80, 0x00, 0x00, 0x22]))).toBe(
        "audio/flac",
      )
      expect(Media.detectMediaType(new TextEncoder().encode("fLaC"))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode("fLaC\x01\0\0\x22"))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode("fLaC\0\0\0\x20"))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode("FORM\0\0\0\0AIFFCOMM"))).toBe("audio/aiff")
      expect(Media.detectMediaType(new TextEncoder().encode("RIFF\0\0\0\0AVI LIST"))).toBe("video/x-msvideo")
      expect(
        Media.detectMediaType(Buffer.from("1a45dfa39f4286810142f7810142f2810442f381084282847765626d", "hex")),
      ).toBe("video/webm")
      expect(
        Media.detectMediaType(Buffer.from("1a45dfa3a34286810142f7810142f2810442f381084282886d6174726f736b61", "hex")),
      ).toBe("video/x-matroska")
      expect(Media.detectMediaType(Buffer.from(`OggS\0\x02${"\0".repeat(20)}\x01\x2a\x80theora`, "latin1"))).toBe(
        "video/ogg",
      )
      expect(Media.detectMediaType(Uint8Array.from([0xff, 0xfe, 0x61, 0x00]))).toBeUndefined()
      expect(Media.bytes(PNG).mediaType).toBe("image/png")
      expect(Media.bytes(Uint8Array.from([1, 2, 3])).mediaType).toBe("application/octet-stream")
      expect(Media.bytes(Uint8Array.from([1, 2, 3]), "image/x-custom").mediaType).toBe("image/x-custom")
      // Base64 sniffing covers the full 64-byte EBML DocType scan (matroska at bytes 53..64).
      const lateMkv = Buffer.alloc(72)
      lateMkv.set([0x1a, 0x45, 0xdf, 0xa3], 0)
      lateMkv.set(Buffer.from("4282886d6174726f736b61", "hex"), 53)
      const lateMkvBase64 = lateMkv.toString("base64")
      expect(Media.make(lateMkvBase64).mediaType).toBe("video/x-matroska")
      const longPng = Buffer.concat([PNG, Buffer.alloc(64)]).toString("base64")
      for (const width of [64, 76]) {
        for (const eol of ["\n", "\r\n"]) {
          const wrap = (value: string) => value.match(new RegExp(`.{1,${width}}`, "g"))!.join(eol)
          expect(Media.make(wrap(longPng)).mediaType).toBe("image/png")
          expect(Media.make(wrap(lateMkvBase64)).mediaType).toBe("video/x-matroska")
        }
      }
    }),
  )

  it.effect("ignores dotless, hidden, and prototype-key extensions", () =>
    Effect.sync(() => {
      const empty = new Uint8Array()
      for (const path of [
        "png",
        "dir/png",
        "dir.png/file",
        "dir.png\\file",
        ".png",
        "dir/.png",
        "a.",
        "foo.constructor",
        "foo.__proto__",
      ]) {
        expect(fileMediaType(empty, path)).toBeUndefined()
      }
      expect(fileMediaType(empty, "a.png")).toBe("image/png")
      expect(fileMediaType(empty, "dir.v1/a.PNG")).toBe("image/png")
      expect(fileMediaType(empty, "dir.v1\\a.PNG")).toBe("image/png")
      expect(mediaTypeExtension("constructor")).toBeUndefined()
      expect(mediaTypeExtension("__proto__")).toBeUndefined()
      expect(mediaTypeExtension("audio/x-flac")).toBe("flac")
    }),
  )

  it.effect("tells ISO-BMFF brands apart", () =>
    Effect.sync(() => {
      const ftyp = (hex: string) => Uint8Array.from(Buffer.from(hex, "hex"))
      expect(Media.detectMediaType(ftyp("000000206674797061766966000000004d695072617669666d6961666d696631"))).toBe(
        "image/avif",
      )
      expect(Media.detectMediaType(ftyp("000000186674797061766973000000006d73663161766973"))).toBe("image/avif")
      expect(Media.detectMediaType(ftyp("000000246674797068656963000000006d6966314d6950726d6961664d694842"))).toBe(
        "image/heic",
      )
      expect(Media.detectMediaType(ftyp("00000018667479706d69663100000000617669666d69663100000000"))).toBe("image/avif")
      expect(Media.detectMediaType(ftyp("00000018667479706d69663100000000686569636d69663100000000"))).toBe("image/heic")
      expect(Media.detectMediaType(ftyp("000000206674797069736f6d0000020069736f6d69736f32617663316d703431"))).toBe(
        "video/mp4",
      )
      expect(Media.detectMediaType(ftyp("00000014667479707174202000000200717420200000000877696465"))).toBe(
        "video/quicktime",
      )
      expect(Media.detectMediaType(ftyp("0000001c667479704d344120000002004d34412069736f6d69736f3200000008"))).toBe(
        "audio/mp4",
      )
      expect(Media.detectMediaType(ftyp("00000014667479706d703432000000006d703432"))).toBe("video/mp4")
      expect(Media.detectMediaType(ftyp("00000014667479704d534e56000000006d703431"))).toBe("video/mp4")
      expect(Media.detectMediaType(ftyp("0000001466747970787878780000000079797979"))).toBeUndefined()
      expect(Media.detectMediaType(ftyp("000000136674797069736f6d0000000069736f6d"))).toBeUndefined()
      expect(Media.detectMediaType(ftyp("000000086674797069736f6d00000000"))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode('let ftype = "text/plain"\n'))).toBeUndefined()
      expect(Media.detectMediaType(new TextEncoder().encode("let ftypisom = 1\n"))).toBeUndefined()
      expect(Media.bytes(ftyp("000000206674797061766966000000004d695072617669666d6961666d696631")).kind).toBe("image")
    }),
  )

  it.effect("materializes url assets through the request executor once", () =>
    Effect.gen(function* () {
      const requests = yield* Ref.make<Array<HttpClientRequest.HttpClientRequest>>([])
      const asset = Media.url("https://cdn.example.test/generated", {
        expiresAt: 42,
        headers: { authorization: "Bearer media" },
        native: { example: { id: "gen_1" } },
      })
      const program = Effect.gen(function* () {
        const first = yield* ai.media.bytes(asset)
        const second = yield* ai.media.bytes(asset)
        expect(second).toBe(first)
        expect(first).toEqual(PNG)
        expect(yield* ai.media.base64(asset)).toBe(Buffer.from(PNG).toString("base64"))
        expect(yield* ai.media.dataUrl(asset)).toBe(
          `data:application/octet-stream;base64,${Buffer.from(PNG).toString("base64")}`,
        )

        const owned = yield* ai.media.materialize(asset)
        expect(owned.source).toEqual({ type: "bytes", data: PNG, mediaType: "image/png" })
        expect(owned.mediaType).toBe("image/png")
        expect(owned.kind).toBe("image")
        expect(owned.expiresAt).toBeUndefined()
        expect(owned.native).toEqual({ example: { id: "gen_1" } })
        expect(yield* ai.media.materialize(owned)).toBe(owned)

        const seen = yield* Ref.get(requests)
        expect(seen).toHaveLength(1)
        expect(seen[0].url).toBe("https://cdn.example.test/generated")
        expect(seen[0].headers.authorization).toBe("Bearer media")
      })
      yield* program.pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Ref.update(requests, (all) => [...all, input.request]).pipe(
              Effect.map(() => input.respond(PNG, { headers: { "content-type": "image/png" } })),
            ),
          ),
        ),
      )
    }),
  )

  it.effect("caches decoded base64 bytes and encodes owned bytes lazily", () =>
    Effect.gen(function* () {
      const fromBase64 = Media.base64("AQID", "image/png")
      const decoded = yield* ai.media.bytes(fromBase64)
      expect(decoded).toEqual(Uint8Array.from([1, 2, 3]))
      expect(yield* ai.media.bytes(fromBase64)).toBe(decoded)
      expect(yield* ai.media.base64(fromBase64)).toBe("AQID")

      const fromBytes = Media.bytes(Uint8Array.from([1, 2, 3]), "image/png")
      const encoded = yield* ai.media.base64(fromBytes)
      expect(encoded).toBe("AQID")
      expect(yield* ai.media.base64(fromBytes)).toBe(encoded)
      expect(yield* ai.media.dataUrl(fromBytes)).toBe("data:image/png;base64,AQID")

      const invalid = yield* ai.media.bytes(Media.base64("not base64!", "image/png")).pipe(Effect.flip)
      expect(invalid.reason._tag).toBe("InvalidRequest")
      const ref = yield* ai.media.bytes(Media.ref("openai", "file_1")).pipe(Effect.flip)
      expect(ref.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(scriptedResponses(["unused"]))),
  )

  it.effect("serializes assets inside messages and restores them as Media.Asset", () =>
    Effect.sync(() => {
      const codec = Schema.fromJsonString(Message)
      const message = Message.user([
        MediaPart.make(Media.base64("AQID", "image/png", { info: { width: 1, height: 1 } }), { filename: "a.png" }),
        MediaPart.make(Media.url("https://example.test/b.pdf", { mediaType: "application/pdf", expiresAt: 7 })),
      ])
      const json = Schema.encodeSync(codec)(message)
      expect(json).not.toContain("null")
      const restored = Schema.decodeSync(codec)(json)
      expect(restored.role).toBe("user")
      const parts = restored.role === "user" ? restored.content.filter((part) => part.type === "media") : []
      expect(parts).toHaveLength(2)
      expect(parts[0].media).toBeInstanceOf(Media.Asset)
      expect(parts[0].media.source).toEqual({ type: "base64", data: "AQID", mediaType: "image/png" })
      expect(parts[0].media.info).toEqual({ width: 1, height: 1 })
      expect(parts[0].filename).toBe("a.png")
      expect(parts[1].media.kind).toBe("document")
      expect(parts[1].media.expiresAt).toBe(7)
    }),
  )

  it.effect("keeps transient url download headers out of toJSON and AssetSchema encoding", () =>
    Effect.sync(() => {
      const asset = Media.url("https://cdn.example.test/video.mp4", {
        mediaType: "video/mp4",
        expiresAt: 42,
        headers: { "x-goog-api-key": "secret" },
      })
      const source = { type: "url", url: "https://cdn.example.test/video.mp4", mediaType: "video/mp4", expiresAt: 42 }

      expect(asset.toJSON()).not.toHaveProperty("headers")
      expect(JSON.stringify(asset)).not.toContain("secret")
      expect(asset.toJSON().source).toEqual(source)

      const encoded = Schema.encodeSync(Media.AssetSchema)(asset)
      expect(encoded).not.toHaveProperty("headers")
      expect(encoded.source).toEqual(source)

      const codec = Schema.fromJsonString(Media.AssetSchema)
      const json = Schema.encodeSync(codec)(asset)
      expect(json).not.toContain("secret")
      const restored = Schema.decodeSync(codec)(json)
      expect(restored).toBeInstanceOf(Media.Asset)
      expect(restored.source).toEqual(source)
      expect(restored.expiresAt).toBe(42)
      expect(restored.headers).toBeUndefined()
    }),
  )

  it.live("keeps url download headers off cross-origin redirects", () =>
    Effect.gen(function* () {
      const seen: Array<{ server: string; path: string; key: string | null }> = []
      const serve = (name: string, respond: (path: string) => Response) =>
        Effect.acquireRelease(
          Effect.sync(() =>
            Bun.serve({
              hostname: "127.0.0.1",
              port: 0,
              fetch: (request) => {
                const path = new URL(request.url).pathname
                seen.push({ server: name, path, key: request.headers.get("x-goog-api-key") })
                return respond(path)
              },
            }),
          ),
          (server) => Effect.promise(() => server.stop(true)),
        )
      const cdn = yield* serve("cdn", () => new Response(PNG, { headers: { "content-type": "image/png" } }))
      const issuer = yield* serve(
        "issuer",
        (path) =>
          new Response(null, {
            status: path === "/file" ? 302 : 307,
            headers: { location: path === "/file" ? "/moved" : `${cdn.url.origin}/video.mp4` },
          }),
      )
      const asset = Media.url(new URL("/file", issuer.url).href, { headers: { "x-goog-api-key": "media-secret" } })

      expect(yield* ai.media.bytes(asset).pipe(Effect.provide(RequestExecutor.fetchHttp))).toEqual(PNG)
      expect(seen).toEqual([
        { server: "issuer", path: "/file", key: "media-secret" },
        { server: "issuer", path: "/moved", key: "media-secret" },
        { server: "cdn", path: "/video.mp4", key: null },
      ])
    }),
  )

  it.effect("fails url downloads with non-2xx status as a typed AIError keeping http and body", () =>
    Effect.gen(function* () {
      const body = JSON.stringify({ error: { message: "file expired" } })
      const error = yield* ai.media
        .bytes(Media.url("https://cdn.example.test/expired.png"))
        .pipe(
          Effect.flip,
          Effect.provide(
            dynamicResponse((input) =>
              Effect.succeed(input.respond(body, { status: 404, headers: { "content-type": "application/json" } })),
            ),
          ),
        )
      expect(error).toBeInstanceOf(AIError)
      expect(error.message).toContain("file expired")
      expect(error.reason.http?.status).toBe(404)
      expect(error.reason.http?.url).toBe("https://cdn.example.test/expired.png")
      expect(error.reason.body).toBe(body)
    }),
  )

  it.effect("reads files with sniffed media types and writes materialized assets", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem
      const dir = yield* fs.makeTempDirectoryScoped()
      const source = `${dir}/source.bin`
      yield* fs.writeFile(source, PNG)

      const asset = yield* ai.media.file(source)
      expect(asset.mediaType).toBe("image/png")
      expect(asset.source).toEqual({ type: "bytes", data: PNG, mediaType: "image/png" })

      const plain = `${dir}/notes.md`
      yield* fs.writeFile(plain, new TextEncoder().encode("# hi"))
      expect((yield* ai.media.file(plain)).mediaType).toBe("text/markdown")

      for (const [name, mediaType] of [
        ["photo.avif", "image/avif"],
        ["photo.HEIC", "image/heic"],
        ["photo.heif", "image/heif"],
        ["clip.mov", "video/quicktime"],
      ]) {
        yield* fs.writeFile(`${dir}/${name}`, Uint8Array.from([1, 2, 3]))
        expect((yield* ai.media.file(`${dir}/${name}`)).mediaType).toBe(mediaType)
      }

      const target = `${dir}/copy.png`
      yield* ai.media.write(Media.base64("AQID", "image/png"), target)
      expect(yield* fs.readFile(target)).toEqual(Uint8Array.from([1, 2, 3]))

      const missing = yield* ai.media.file(`${dir}/missing.png`).pipe(Effect.flip)
      expect(missing.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(NodeFileSystem.layer), Effect.provide(scriptedResponses(["unused"]))),
  )

  it.effect("streams a URL download into place and leaves an existing file alone when the download fails", () =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem
      const dir = yield* fs.makeTempDirectoryScoped()
      const target = `${dir}/clip.mp4`

      yield* ai.media.write(Media.url("https://cdn.example.test/ok.mp4"), target)
      expect(yield* fs.readFile(target)).toEqual(Uint8Array.from([7, 8, 9]))

      const error = yield* ai.media.write(Media.url("https://cdn.example.test/expired.mp4"), target).pipe(Effect.flip)
      expect(error.reason.http?.status).toBe(404)
      expect(yield* fs.readFile(target)).toEqual(Uint8Array.from([7, 8, 9]))
      expect(yield* fs.readDirectory(dir)).toEqual(["clip.mp4"])
    }).pipe(
      Effect.provide(NodeFileSystem.layer),
      Effect.provide(
        dynamicResponse((input) =>
          Effect.succeed(
            input.request.url.endsWith("/ok.mp4")
              ? input.respond(Uint8Array.from([7, 8, 9]), { headers: { "content-type": "video/mp4" } })
              : input.respond("file expired", { status: 404 }),
          ),
        ),
      ),
    ),
  )
})
