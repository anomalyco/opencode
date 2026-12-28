import { Database as Sqlite } from "bun:sqlite"
import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ContentHeaders } from "../src/content-headers"
import { ServerFetch } from "../src/fetch"
import { ServerProcess } from "../src/process"

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const text = Buffer.from("workspace file contents").toString("base64")
const svg = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"/>').toString("base64")
const html = Buffer.from("<!doctype html><script>alert(1)</script>").toString("base64")
const hash = (base64: string) => createHash("sha256").update(Buffer.from(base64, "base64")).digest("hex")
const size = (base64: string) => Buffer.from(base64, "base64").byteLength

const user: SessionMessageInfo = {
  id: "msg_media_user",
  type: "user",
  text: "See attached",
  files: [
    { data: png, mime: "image/png", source: { type: "inline" }, name: "shot.png" },
    {
      data: text,
      mime: "text/plain",
      source: { type: "uri", uri: "file:///workspace/readme.txt" },
      name: "readme.txt",
    },
    { data: svg, mime: "image/svg+xml", source: { type: "inline" }, name: "xss.svg" },
    { data: html, mime: "text/html", source: { type: "inline" }, name: "xss.html" },
  ],
  time: { created: 100 },
}

const assistant: SessionMessageInfo = {
  id: "msg_media_assistant",
  type: "assistant",
  agent: "build",
  model: { providerID: "test", id: "test" },
  content: [
    {
      type: "tool",
      id: "call_read_img",
      name: "read",
      executed: true,
      state: {
        status: "completed",
        input: { path: "shot.png" },
        content: [{ type: "file", uri: `data:image/png;base64,${png}`, mime: "image/png", name: "shot.png" }],
      },
      time: { created: 110, ran: 111, completed: 112 },
    },
  ],
  finish: "stop",
  time: { created: 110, completed: 120 },
}

const serve = (database: string, mediaBlob: boolean) =>
  ServerFetch.make({
    app: { version: "test" },
    database: { path: database },
    // Its own global config directory, so the developer's global config can't add remote MCP servers.
    config: {
      directory: path.dirname(database),
      project: false,
      content: JSON.stringify(mediaBlob ? { experimental: { media_blob: true } } : {}),
    },
    models: { fetch: false },
    fs: { filewatcher: false },
  })

const client = (handler: (request: Request) => Promise<Response>, capabilities?: string) =>
  OpenCode.make({
    baseUrl: "http://opencode.local",
    ...(capabilities === undefined ? {} : { headers: { "X-OpenCode-Capabilities": capabilities } }),
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })

const media = (base64: string) => `media:${hash(base64)}`
const route = (base64: string) => `http://opencode.local/api/experimental/media/${hash(base64)}`

it.live("serves stored media as refs only to clients that opt in while experimental.media_blob is on", () =>
  Effect.gen(function* () {
    // Acquired first so it is removed after the servers below are released; Windows can't delete an open db.
    const dir = (yield* tmpdirScoped("opencode-media-wire-")).path
    yield* Effect.gen(function* () {
      const database = path.join(dir, "opencode.db")
      const handler = yield* serve(database, true)
      const plain = client(handler)
      const opted = client(handler, "other, Experimental-Media-URI")
      const sessionID = Session.ID.create()

      yield* Effect.promise(async () => {
        const template = await plain.session.create({ title: "Media wire" })
        // With the flag on, import stores the media as blobs.
        await plain.experimental.session.import({ info: { ...template, id: sessionID }, messages: [user, assistant] })

        // Without the capability, reads stay byte-for-byte what was imported.
        expect((await plain.message.list({ sessionID, order: "asc" })).data).toEqual([user, assistant])

        const refs: unknown = (await opted.message.list({ sessionID, order: "asc" })).data
        expect(refs).toEqual([
          {
            ...user,
            files: [
              {
                uri: media(png),
                mime: "image/png",
                source: { type: "inline" },
                name: "shot.png",
                bytes: size(png),
              },
              // Text stays inline: it reaches the model as text anyway.
              {
                data: text,
                mime: "text/plain",
                source: { type: "uri", uri: "file:///workspace/readme.txt" },
                name: "readme.txt",
              },
              {
                uri: media(svg),
                mime: "image/svg+xml",
                source: { type: "inline" },
                name: "xss.svg",
                bytes: size(svg),
              },
              {
                uri: media(html),
                mime: "text/html",
                source: { type: "inline" },
                name: "xss.html",
                bytes: size(html),
              },
            ],
          },
          {
            ...assistant,
            content: [
              {
                type: "tool",
                id: "call_read_img",
                name: "read",
                executed: true,
                state: {
                  status: "completed",
                  input: { path: "shot.png" },
                  content: [{ type: "file", uri: media(png), mime: "image/png", name: "shot.png" }],
                },
                time: { created: 110, ran: 111, completed: 112 },
              },
            ],
          },
        ])
        const single: unknown = await opted.session.message.get({ sessionID, messageID: "msg_media_user" })
        expect(single).toMatchObject({ files: [{ uri: media(png) }, { data: text }, {}, {}] })
        expect(await plain.session.message.get({ sessionID, messageID: "msg_media_user" })).toEqual(user)
        expect((await opted.experimental.session.export({ sessionID })).messages).toEqual([user, assistant])

        // The route serves raw bytes as downloads, with immutable caching and a 304; image types stay usable by <img>.
        const image = await handler(new Request(route(png)))
        expect(image.status).toBe(200)
        expect(image.headers.get("content-type")).toBe("image/png")
        expect(image.headers.get("content-disposition")).toBe("attachment")
        expect(image.headers.get("cache-control")).toBe("private, max-age=31536000, immutable")
        expect(image.headers.get("etag")).toBe(`"${hash(png)}"`)
        expect(image.headers.get("x-content-type-options")).toBe("nosniff")
        expect(image.headers.get("content-security-policy")).toBe(ContentHeaders.CONTENT_SECURITY_POLICY)
        expect(Buffer.from(await image.arrayBuffer()).toString("base64")).toBe(png)
        for (const unsafe of [svg, html]) {
          const response = await handler(new Request(route(unsafe)))
          expect(response.headers.get("content-type")).toBe("application/octet-stream")
          expect(response.headers.get("content-disposition")).toBe("attachment")
          expect(response.headers.get("content-security-policy")).toBe(ContentHeaders.CONTENT_SECURITY_POLICY)
          expect(Buffer.from(await response.arrayBuffer()).toString("base64")).toBe(unsafe)
        }
        const cached = await handler(new Request(route(png), { headers: { "If-None-Match": `W/"${hash(png)}"` } }))
        expect(cached.status).toBe(304)
        expect(cached.headers.get("etag")).toBe(`"${hash(png)}"`)
        expect((await cached.arrayBuffer()).byteLength).toBe(0)
        for (const invalid of ["deadbeef", "A".repeat(64), "g".repeat(64)])
          expect((await handler(new Request(`http://opencode.local/api/experimental/media/${invalid}`))).status).toBe(
            400,
          )
        expect(
          (await handler(new Request(`http://opencode.local/api/experimental/media/${"0".repeat(64)}`))).status,
        ).toBe(404)
        expect(Buffer.from(await opted.experimental.media.get({ hash: hash(png) })).toString("base64")).toBe(png)

        // A `media:` ref a client received can be sent back as an attachment; pending input keeps it a ref.
        const queued = await opted.session.prompt({
          sessionID,
          text: "Again",
          files: [{ uri: media(png), name: "again.png" }],
          delivery: "queue",
          resume: false,
        })
        const pending: unknown = await opted.session.inbox.list({ sessionID })
        expect(pending).toMatchObject([
          {
            id: queued.id,
            payload: {
              files: [{ uri: media(png), mime: "image/png", name: "again.png", bytes: size(png) }],
            },
          },
        ])
        expect(await plain.session.inbox.list({ sessionID })).toMatchObject([
          { id: queued.id, payload: { files: [{ data: png, mime: "image/png", name: "again.png" }] } },
        ])
        await opted.session.inbox.cancel({ sessionID, inboxID: queued.id })

        // A ref whose blob is gone reaches opted-in clients as the same placeholder inline readers get.
        const gone = "e".repeat(64)
        const orphan = "d".repeat(64)
        const db = new Sqlite(database)
        db.run(
          "INSERT INTO blob_v2 (id, hash, mime, bytes, time_created, time_updated) VALUES ('blb_orphan', ?, 'image/png', 3, 1, 1)",
          [orphan],
        )
        db.run(
          "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, 'user', 1001, 1001, 1001, ?)",
          [
            "msg_orphan_media",
            sessionID,
            JSON.stringify({
              text: "orphan",
              files: [{ uri: `media:${orphan}`, mime: "image/png", name: "gone.png", source: { type: "inline" } }],
              time: { created: 1001 },
            }),
          ],
        )
        db.run(
          "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, 'user', 1000, 1000, 1000, ?)",
          [
            "msg_gone_media",
            sessionID,
            JSON.stringify({
              text: "gone",
              files: [{ uri: `media:${gone}`, mime: "image/png", name: "gone.png", source: { type: "inline" } }],
              time: { created: 1000 },
            }),
          ],
        )
        db.close()
        const placeholder = {
          data: Buffer.from("[media unavailable: gone.png (image/png)]").toString("base64"),
          mime: "text/plain",
          source: { type: "inline" },
          name: "gone.png",
        }
        expect(await opted.session.message.get({ sessionID, messageID: "msg_gone_media" })).toMatchObject({
          files: [placeholder],
        })
        expect(await plain.session.message.get({ sessionID, messageID: "msg_gone_media" })).toMatchObject({
          files: [placeholder],
        })
        // A stored blob nothing references is not served by the route, so it is not offered as a ref either.
        expect((await handler(new Request(route(orphan)))).status).toBe(404)
        expect(await opted.session.message.get({ sessionID, messageID: "msg_orphan_media" })).toMatchObject({
          files: [placeholder],
        })
      })

      // Another server over the same database without the flag: opted-in clients get bytes, and the route still
      // serves what stored messages reference.
      const disabled = yield* serve(database, false)
      yield* Effect.promise(async () => {
        expect((await disabled(new Request(route(png)))).status).toBe(200)
        expect(
          (await client(disabled, "experimental-media-uri").message.list({ sessionID, order: "asc" })).data.slice(0, 2),
        ).toEqual([user, assistant])
        expect((await handler(new Request(route(png)))).status).toBe(200)
      })
    })
  }).pipe(Effect.scoped),
)

it.live("follows experimental.media_blob from the session's project config and serves only referenced blobs", () =>
  Effect.gen(function* () {
    const dir = (yield* tmpdirScoped("opencode-media-project-")).path
    yield* Effect.gen(function* () {
      const database = path.join(dir, "opencode.db")
      const global = path.join(dir, "global")
      const project = path.join(dir, "project")
      yield* Effect.promise(async () => {
        await fs.mkdir(global, { recursive: true })
        await fs.mkdir(project, { recursive: true })
        await fs.writeFile(path.join(project, "opencode.json"), JSON.stringify({ experimental: { media_blob: true } }))
      })
      // The flag lives only in the project's config; the server's cwd and global config leave it off.
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: database },
        config: { directory: global, project: true, claude: false },
        models: { fetch: false },
        fs: { filewatcher: false },
      })
      const plain = client(handler)
      const opted = client(handler, "experimental-media-uri")

      yield* Effect.promise(async () => {
        const session = await plain.session.create({ location: { directory: project } })
        const queued = await opted.session.prompt({
          sessionID: session.id,
          text: "Look",
          files: [{ uri: `data:image/png;base64,${png}`, name: "shot.png" }],
          delivery: "queue",
          resume: false,
        })
        expect(await opted.session.inbox.list({ sessionID: session.id })).toMatchObject([
          { id: queued.id, payload: { files: [{ uri: media(png), mime: "image/png", name: "shot.png" }] } },
        ])
        expect(await plain.session.inbox.list({ sessionID: session.id })).toMatchObject([
          { id: queued.id, payload: { files: [{ data: png, mime: "image/png", name: "shot.png" }] } },
        ])
        expect((await handler(new Request(route(png)))).status).toBe(200)

        // A blob no message or inbox item references is unreadable, by route or as a prompt attachment.
        const db = new Sqlite(database)
        db.run(
          "INSERT INTO blob_v2 (id, hash, mime, bytes, time_created, time_updated) VALUES ('blb_unreferenced', ?, 'text/plain', ?, 1, 1)",
          [hash(text), size(text)],
        )
        db.close()
        expect((await handler(new Request(route(text)))).status).toBe(404)
        const attached = await opted.session
          .prompt({ sessionID: session.id, text: "Steal", files: [{ uri: media(text) }], resume: false })
          .then(
            () => undefined,
            (error: unknown) => error,
          )
        expect(attached).toBeDefined()
        expect(await plain.session.inbox.list({ sessionID: session.id })).toHaveLength(1)
      })
    })
  }).pipe(Effect.scoped),
)

it.live("serves byte ranges and image variants of media a message still references", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-media-variants-")).path
    const start = (experimental: Record<string, boolean>) =>
      ServerProcess.start<never, never>({
        app: { version: "test" },
        hostname: "127.0.0.1",
        port: 0,
        password: "secret",
        database: { path: path.join(root, "opencode.db") },
        config: { directory: root, project: false, content: JSON.stringify({ experimental }) },
        models: { fetch: false },
        fetch: () => Promise.resolve(new Response(null, { status: 404 })),
        fs: { filewatcher: false },
      }).pipe(Effect.map((server) => HttpServer.formatAddress(server.address)))
    const base = yield* start({ media_blob: true })
    const off = yield* start({ media_blob: false })
    yield* Effect.promise(async () => {
      const headers = { authorization: `Basic ${btoa("opencode:secret")}` }
      const api = OpenCode.make({ baseUrl: base, headers })
      const photo = Buffer.from(await new Bun.Image(Buffer.from(png, "base64")).resize(500, 400).png().bytes())
      const image = Buffer.concat([photo, Buffer.alloc(300_000, "tail")]).toString("base64")
      const drawing = Buffer.from("<svg/>").toString("base64")
      const template = await api.session.create({ location: { directory: root } })
      const file = (data: string, mime: string) => ({ data, mime, source: { type: "inline" as const } })
      await api.experimental.session.import({
        info: { ...template, id: "ses_media_variants" },
        messages: [
          { ...user, files: [file(image, "image/png"), file(drawing, "image/svg+xml"), file(png, "image/png")] },
        ],
      })
      const get = async (route: string, more: Record<string, string> = {}, from = base) => {
        const response = await fetch(`${from}/api/experimental/media/${route}`, { headers: { ...headers, ...more } })
        return { status: response.status, headers: response.headers, body: Buffer.from(await response.arrayBuffer()) }
      }
      const original = Buffer.from(image, "base64")
      const etag = `"${hash(image)}"`

      const part = await get(hash(image), { range: "bytes=100000-", "if-range": etag })
      expect(part.status).toBe(206)
      expect(part.headers.get("content-range")).toBe(`bytes 100000-${original.length - 1}/${original.length}`)
      expect(part.headers.get("content-length")).toBe(String(original.length - 100000))
      expect(part.body.equals(original.subarray(100000))).toBe(true)
      expect((await get(hash(image), { range: "bytes=0-9" })).body.equals(original.subarray(0, 10))).toBe(true)
      // What the client has began as something else, so it gets all of it.
      const whole = await get(hash(image), { range: "bytes=100000-", "if-range": '"other"' })
      expect([whole.status, whole.body.length]).toEqual([200, original.length])
      expect(whole.headers.get("accept-ranges")).toBe("bytes")
      const beyond = await get(hash(image), { range: `bytes=${original.length}-` })
      expect([beyond.status, beyond.headers.get("content-range")]).toEqual([416, `bytes */${original.length}`])

      const small = await get(`${hash(image)}/320w`)
      expect(small.status).toBe(200)
      expect(await new Bun.Image(small.body).metadata()).toMatchObject({ format: "webp", width: 320, height: 256 })
      expect(Object.fromEntries(small.headers)).toMatchObject({
        "content-type": "image/webp",
        "cache-control": "private, max-age=31536000, immutable",
        "x-content-type-options": "nosniff",
        "content-security-policy": ContentHeaders.CONTENT_SECURITY_POLICY,
      })
      const tag = small.headers.get("etag")!
      expect(tag).not.toBe(etag)
      expect((await get(`${hash(image)}/320w`, { "if-none-match": tag })).status).toBe(304)
      expect((await get(`${hash(image)}/320w`, { "if-none-match": etag })).status).toBe(200)
      expect((await get(`${hash(image)}/640w`)).headers.get("etag")).not.toBe(tag)

      // `*` stands for whatever there is, so it needs a variant to match.
      expect((await get(`${hash(image)}/320w`, { "if-none-match": "*" })).status).toBe(304)
      expect((await get(`${hash(drawing)}/320w`, { "if-none-match": "*" })).status).toBe(422)
      for (const nonMatch of ["W/*", 'W/"a,*,b"', '"other", *', `${tag}, *`]) {
        expect((await get(`${hash(image)}/320w`, { "if-none-match": nonMatch })).status).toBe(200)
        expect((await get(hash(image), { "if-none-match": nonMatch })).status).toBe(200)
      }

      const refused = async (route: string, from = base) => {
        const { status, headers, body } = await get(route, {}, from)
        return [status, headers.get("retry-after"), JSON.parse(body.toString())]
      }
      expect(await refused(`${hash(drawing)}/320w`)).toEqual([
        422,
        null,
        {
          _tag: "MediaVariantUnavailableError",
          message: "No 320w variant of this media: undecodable",
          reason: "undecodable",
          bytes: 6,
        },
      ])
      expect(await refused(`${"0".repeat(64)}/320w`)).toMatchObject([404, null, { _tag: "FileNotFoundError" }])
      expect(await refused(`${hash(image)}/320w`, off)).toEqual([
        503,
        null,
        {
          _tag: "ServiceUnavailableError",
          message: "Image variants are off. Turn on the media_blob flag.",
          service: "media_blob",
        },
      ])
      // The original stays readable without the flag.
      expect((await get(hash(image), {}, off)).status).toBe(200)
      expect((await get(`${hash(image)}/321w`)).status).toBe(400)

      // Stored, but in no message.
      const loose = Buffer.from(await new Bun.Image(photo).resize(450).png().bytes())
      const stored = await fetch(`${base}/api/experimental/blob`, {
        method: "POST",
        headers,
        body: new Uint8Array(loose),
      })
      expect(stored.status).toBe(200)
      const known = hash(loose.toString("base64"))
      for (const route of [known, `${known}/320w`]) expect((await get(route)).status).toBe(404)

      // Still the client's without reading it again.
      if (process.platform !== "win32" && process.getuid?.() !== 0) {
        const kept = path.join(Global.Path.data, "blobs", hash(image))
        await fs.chmod(kept, 0)
        try {
          expect((await get(hash(image), { "if-none-match": etag })).status).toBe(304)
        } finally {
          await fs.chmod(kept, 0o400)
        }
      }

      await api.session.remove({ sessionID: "ses_media_variants" })
      for (const route of [hash(image), `${hash(image)}/320w`])
        for (const known of [undefined, etag, tag, "*"])
          expect([route, known, (await get(route, known ? { "if-none-match": known } : {})).status]).toEqual([
            route,
            known,
            404,
          ])
    })
  }).pipe(Effect.scoped),
)

it.live("serves byte ranges of media from before the blob store", () =>
  Effect.gen(function* () {
    const dir = (yield* tmpdirScoped("opencode-media-legacy-")).path
    const database = path.join(dir, "opencode.db")
    const handler = yield* serve(database, true)
    yield* Effect.promise(async () => {
      const session = await client(handler).session.create({})
      const data = Buffer.from("0123456789")
      const db = new Sqlite(database)
      const id = createHash("sha256").update(data).digest("hex")
      db.run("INSERT INTO blob (hash, mime, bytes, data, time_created) VALUES (?, 'image/png', 10, ?, 1)", [id, data])
      db.run("INSERT INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, 'msg_legacy', ?, 1)", [
        session.id,
        id,
      ])
      db.close()
      const get = async (headers: Record<string, string>) => {
        const response = await handler(new Request(`http://opencode.local/api/experimental/media/${id}`, { headers }))
        return [response.status, await response.text()]
      }
      expect(await get({})).toEqual([200, "0123456789"])
      expect(await get({ range: "bytes=3-5" })).toEqual([206, "345"])
      expect(await get({ range: "bytes=-2" })).toEqual([206, "89"])
      expect(await get({ "if-none-match": `"${id}"` })).toEqual([304, ""])
    })
  }).pipe(Effect.scoped),
)
