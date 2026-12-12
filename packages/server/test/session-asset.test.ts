import { Database } from "bun:sqlite"
import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { expect, test } from "bun:test"
import { OpenCode, type SessionMessageInfo, type SessionMessageToolStateCompleted } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { SessionAsset } from "@opencode/core/session/asset"
import { DateTime, Effect, Schema } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const gif = "R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="
const sha = (base64: string) => `sha256:${createHash("sha256").update(Buffer.from(base64, "base64")).digest("hex")}`
const created = { created: 100 }
const inline = { type: "inline" } as const
const FENCE = "`".repeat(3)

it.live("indexes a session's media and lists it by type, source, message and page, before a staged revert", () =>
  Effect.gen(function* () {
    // Acquired first so it is removed after the server below is released; Windows can't delete an open db.
    const root = (yield* tmpdirScoped("opencode-session-asset-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const database = path.join(root, "opencode.db")
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: database },
        // Its own global config directory, so the developer's global config can't add remote MCP servers. With
        // media_blob on, files are stored as `media:` refs in blob_v2.
        config: {
          directory: root,
          project: false,
          content: JSON.stringify({ experimental: { media_blob: true, session_asset: true } }),
        },
        models: { fetch: false },
        fs: { filewatcher: false },
      })
      const client = OpenCode.make({
        baseUrl: "http://opencode.local",
        fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
          preconnect: fetch.preconnect,
        }),
      })
      const sessionID = Session.ID.create()
      const generated = path.join(root, "generated", "cat.png")

      const result = yield* Effect.promise(async () => {
        await fs.mkdir(path.join(directory, "out"), { recursive: true })
        await fs.mkdir(path.dirname(generated))
        await Promise.all([
          fs.writeFile(path.join(directory, "clip.mp4"), "video"),
          fs.writeFile(path.join(directory, "out", "still.png"), "image"),
          fs.writeFile(path.join(directory, "out", "render.png"), "image"),
          fs.writeFile(path.join(directory, "out", "extra.wav"), "audio"),
          fs.writeFile(generated, "image"),
        ])
        const template = await client.session.create({ title: "Media", location: { directory } })
        const messages: SessionMessageInfo[] = [
          {
            id: "msg_a",
            type: "user",
            text: "Look",
            files: [
              { data: png, mime: "image/png", source: inline, name: "shot.png" },
              // The same bytes again show once.
              { data: png, mime: "image/png", source: inline, name: "copy.png" },
              { data: gif, mime: "video/mp4", source: inline, name: "demo.mp4" },
              { data: gif, mime: "text/plain", source: inline, name: "notes.txt" },
              // Read from a file that is still there: keyed by it, as the reply naming it below.
              {
                data: gif,
                mime: "image/gif",
                source: { type: "uri", uri: pathToFileURL(path.join(directory, "out", "still.png")).href },
              },
            ],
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
                  content: [
                    { type: "text", text: "Read it" },
                    { type: "file", uri: `data:image/gif;base64,${gif}`, mime: "image/gif" },
                  ],
                },
                time: { created: 110, ran: 111, completed: 112 },
              },
              {
                type: "tool",
                id: "call_write",
                name: "write",
                executed: true,
                state: {
                  status: "completed",
                  input: { path: "out/render.png", content: "" },
                  content: [{ type: "text", text: "Wrote it" }],
                },
                time: { created: 113, ran: 114, completed: 115 },
              },
              {
                type: "text",
                // Rooted at the project, with the project's folder repeated, missing, and a mention of a mention.
                text: `Rendered \`clip.mp4\` and \`/out/still.png\` (also \`project/out/still.png\`), not missing.mp4 or @shot.png.`,
              },
              // Each text part counts its own mentions, and a folder one names applies to bare names in the next.
              { type: "text", text: `Again: clip.mp4, in \`${path.join(directory, "out")}${path.sep}\`` },
              { type: "text", text: "Then `extra.wav`" },
            ],
            finish: "stop",
            time: { created: 110, completed: 120 },
          },
          {
            id: "msg_c",
            type: "synthetic",
            text: `Image request finished. Saved image: ${generated} (test/image).`,
            metadata: { source: "generate_image", state: "completed" },
            time: created,
          },
          {
            id: "msg_d",
            type: "assistant",
            agent: "build",
            model: { providerID: "test", id: "test" },
            // Not finished, so what it names isn't read yet.
            content: [{ type: "text", text: "Rendering `clip.mp4`" }],
            time: { created: 130 },
          },
          {
            id: "msg_e",
            type: "user",
            text: "Later",
            // Its file is gone, so its bytes key it.
            files: [
              {
                data: gif,
                mime: "image/gif",
                source: { type: "uri", uri: pathToFileURL(path.join(directory, "gone.gif")).href },
              },
            ],
            time: created,
          },
        ]
        await client.experimental.session.import({
          info: { ...template, id: sessionID },
          location: { directory },
          messages,
        })
        const all = await client.experimental.session.asset({ sessionID })
        const again = await client.experimental.session.asset({ sessionID })
        const distinct = await client.experimental.session.asset({ sessionID, distinct: true })
        const videos = await client.experimental.session.asset({ sessionID, type: ["video"] })
        const replies = await client.experimental.session.asset({ sessionID, source: "reply", messageID: "msg_b" })
        const first = await client.experimental.session.asset({ sessionID, limit: 3 })
        const second = await client.experimental.session.asset({
          sessionID,
          limit: 3,
          cursor: first.cursor.next ?? undefined,
        })
        const newest = await client.experimental.session.asset({ sessionID, order: "desc", limit: 5 })
        const older = await client.experimental.session.asset({
          sessionID,
          order: "desc",
          limit: 5,
          cursor: newest.cursor.next ?? undefined,
        })
        const visual = await client.experimental.session.asset({
          sessionID,
          type: ["image", "video"],
          distinct: true,
          counts: true,
        })
        const db = new Database(database)
        db.run("UPDATE session_v2 SET revert = ? WHERE id = ?", [JSON.stringify({ messageID: "msg_c" }), sessionID])
        db.close()
        const reverted = await client.experimental.session.asset({ sessionID })
        const missing = await handler(
          new Request(`http://opencode.local/api/experimental/session/${Session.ID.create()}/asset`),
        )
        return {
          all,
          again,
          distinct,
          videos,
          replies,
          first,
          second,
          newest,
          older,
          visual,
          reverted,
          missing: missing.status,
        }
      })

      const summary = (list: typeof result.all) =>
        list.data.map((asset) => [
          asset.id,
          asset.source,
          asset.type,
          asset.key,
          asset.path ?? asset.blobID?.slice(0, 5),
        ])
      const file = (...parts: string[]) => `file:local:${path.join(directory, ...parts)}`
      expect(summary(result.all)).toEqual([
        ["msg_a:file:0", "user", "image", sha(png), "blob_"],
        ["msg_a:file:2", "user", "video", sha(gif), "blob_"],
        ["msg_a:file:4", "user", "image", file("out", "still.png"), path.join(directory, "out", "still.png")],
        ["msg_b:tool:call_read:1", "tool", "image", sha(gif), "blob_"],
        [
          "msg_b:written:call_write",
          "written",
          "image",
          file("out", "render.png"),
          path.join(directory, "out", "render.png"),
        ],
        ["msg_b:text:0:0", "reply", "video", file("clip.mp4"), path.join(directory, "clip.mp4")],
        ["msg_b:text:0:1", "reply", "image", file("out", "still.png"), path.join(directory, "out", "still.png")],
        ["msg_b:text:2:0", "reply", "audio", file("out", "extra.wav"), path.join(directory, "out", "extra.wav")],
        ["msg_c:generated:0", "generated", "image", `file:local:${generated}`, generated],
        ["msg_e:file:0", "user", "image", sha(gif), "blob_"],
      ])
      expect(result.all.cursor.next).toBeUndefined()
      // Keyed by its file, it keeps the bytes it was sent with.
      expect(result.all.data.find((asset) => asset.id === "msg_a:file:4")).toMatchObject({
        environmentID: "local",
        blobID: expect.stringMatching(/^blob_/),
        bytes: Buffer.from(gif, "base64").length,
      })
      expect(result.all.data.find((asset) => asset.id === "msg_b:text:0:0")).toMatchObject({
        sessionID,
        messageID: "msg_b",
        mime: "video/mp4",
        name: "clip.mp4",
        bytes: 5,
      })
      // Indexing again changes nothing.
      expect(result.again.data).toEqual(result.all.data)
      expect(result.distinct.data.map((asset) => asset.id)).toEqual([
        "msg_a:file:0",
        "msg_a:file:2",
        "msg_a:file:4",
        "msg_b:written:call_write",
        "msg_b:text:0:0",
        "msg_b:text:2:0",
        "msg_c:generated:0",
      ])
      expect(result.videos.data.map((asset) => asset.id)).toEqual(["msg_a:file:2", "msg_b:text:0:0"])
      expect(result.replies.data.map((asset) => asset.id)).toEqual([
        "msg_b:text:0:0",
        "msg_b:text:0:1",
        "msg_b:text:2:0",
      ])
      expect([...result.first.data, ...result.second.data]).toEqual(result.all.data.slice(0, 6))
      expect(result.second.cursor.next).toBeDefined()
      // Newest first, paged by keyset, and every page together is the whole list reversed.
      expect([...result.newest.data, ...result.older.data]).toEqual(result.all.data.toReversed())
      expect(result.older.cursor.next).toBeUndefined()
      expect(result.visual.data.map((asset) => asset.type)).not.toContain("audio")
      expect(result.visual.counts).toEqual({ image: 4, video: 2, audio: 1, document: 0 })
      // A row's time is its message's, not when it was indexed.
      expect(result.all.data.find((asset) => asset.id === "msg_b:text:0:0")?.time.created).toBe(110)
      expect(result.reverted.data.map((asset) => asset.messageID)).toEqual([
        "msg_a",
        "msg_a",
        "msg_a",
        "msg_b",
        "msg_b",
        "msg_b",
        "msg_b",
        "msg_b",
      ])
      expect(result.missing).toBe(404)
    })
  }),
)
it.live("keeps a listed session's assets current with events", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-live-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: path.join(root, "opencode.db") },
        config: { directory: root, project: false, content: JSON.stringify({ experimental: { session_asset: true } }) },
        models: { fetch: false },
        fs: { filewatcher: false },
      })
      const client = OpenCode.make({
        baseUrl: "http://opencode.local",
        fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
          preconnect: fetch.preconnect,
        }),
      })
      const sessionID = Session.ID.create()
      const generated = path.join(root, "cat.png")
      const elsewhere = path.join(root, "elsewhere")

      const result = yield* Effect.promise(async () => {
        await fs.mkdir(directory)
        await fs.mkdir(elsewhere)
        await fs.writeFile(generated, "image")
        // Only the folder the session moves to has the file its reply names.
        await fs.writeFile(path.join(elsewhere, "clip.mp4"), "video")
        await fs.writeFile(path.join(directory, "still.png"), "image")
        await fs.writeFile(path.join(elsewhere, "still.png"), "image")
        const template = await client.session.create({ title: "Live", location: { directory } })
        await client.experimental.session.import({
          info: { ...template, id: sessionID },
          location: { directory },
          messages: [
            {
              id: "msg_a",
              type: "user",
              text: "Look",
              files: [{ data: png, mime: "image/png", source: inline }],
              time: created,
            },
            {
              id: "msg_b",
              type: "assistant",
              agent: "build",
              model: { providerID: "test", id: "test" },
              content: [{ type: "text", text: "Rendered `clip.mp4`" }],
              finish: "stop",
              time: { created: 110, completed: 120 },
            },
          ],
        })
        const before = await client.experimental.session.asset({ sessionID })
        const events: Array<{ type: string; id?: string }> = []
        // Not awaited: the stream ends when the server's scope closes.
        void (async () => {
          for await (const event of client.event.subscribe()) {
            if (event.type === "session.asset.added") events.push({ type: event.type, id: event.data.asset.id })
            if (event.type === "session.asset.removed") events.push({ type: event.type, id: event.data.assetID })
          }
        })().catch(() => undefined)
        const until = async (done: () => boolean) => {
          const deadline = Date.now() + 10_000
          while (!done() && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 20))
        }
        const notice = await client.session.synthetic({
          sessionID,
          text: `Image request finished. Saved image: ${generated} (test/image).`,
          metadata: { source: "generate_image", state: "completed" },
        })
        const id = `${notice.id}:generated:0`
        await until(() => events.some((event) => event.id === id))
        const added = await client.experimental.session.asset({ sessionID })
        // A reply the run left unfinished, which import can't make: the run's end settles it.
        const db = new Database(path.join(root, "opencode.db"))
        db.run(
          "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
          [
            "msg_c",
            sessionID,
            "assistant",
            3,
            130,
            130,
            JSON.stringify({
              time: { created: 130 },
              agent: "build",
              model: { providerID: "test", id: "test" },
              content: [{ type: "text", text: "Rendering `still.png`" }],
            }),
          ],
        )
        db.close()
        // No model is configured, so stop the run the notice started before reverting.
        await client.session.interrupt({ sessionID })
        await client.experimental.session.wait({ sessionID })
        await until(() => events.some((event) => event.id === "msg_c:text:0:0"))
        // Before any list, which would index the session again, events alone found it.
        const pushed = events.map((event) => event.id)
        await client.session.revert.stage({ sessionID, messageID: notice.id, files: false })
        await client.session.revert.commit({ sessionID })
        await until(() => events.some((event) => event.type === "session.asset.removed"))
        const after = await client.experimental.session.asset({ sessionID })
        await client.session.move({ sessionID, directory: elsewhere })
        await until(() => events.some((event) => event.id === "msg_b:text:0:0"))
        const moved = await client.experimental.session.asset({ sessionID })
        return { before, added, after, moved, events, pushed, notice: notice.id }
      })

      expect(result.before.data.map((asset) => asset.id)).toEqual(["msg_a:file:0"])
      const id = `${result.notice}:generated:0`
      expect(result.added.data.map((asset) => asset.id)).toEqual(["msg_a:file:0", id])
      // The interrupted run's end settled the unfinished reply, so what it names shows.
      expect(result.pushed).toEqual([id, "msg_c:text:0:0"])
      expect(result.events).toEqual([
        { type: "session.asset.added", id },
        { type: "session.asset.added", id: "msg_c:text:0:0" },
        { type: "session.asset.removed", id },
        // A move resolves the reply's names against the new folder.
        { type: "session.asset.added", id: "msg_b:text:0:0" },
      ])
      expect(result.after.data.map((asset) => asset.id)).toEqual(["msg_a:file:0", "msg_c:text:0:0"])
      expect(result.moved.data.map((asset) => asset.path ?? asset.id)).toEqual([
        "msg_a:file:0",
        path.join(elsewhere, "clip.mp4"),
        path.join(elsewhere, "still.png"),
      ])
    })
  }),
)

it.live(
  "indexes path attachments, file:// URLs and legacy notices, skips code blocks, and survives a missing directory",
  () =>
    Effect.gen(function* () {
      const root = (yield* tmpdirScoped("opencode-session-asset-edges-")).path
      yield* Effect.gen(function* () {
        const directory = path.join(root, "project")
        const database = path.join(root, "opencode.db")
        const handler = yield* ServerFetch.make({
          app: { version: "test" },
          database: { path: database },
          config: {
            directory: root,
            project: false,
            content: JSON.stringify({ experimental: { session_asset: true } }),
          },
          models: { fetch: false },
          fs: { filewatcher: false },
        })
        const client = OpenCode.make({
          baseUrl: "http://opencode.local",
          fetch: Object.assign(
            (input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)),
            {
              preconnect: fetch.preconnect,
            },
          ),
        })
        const sessionID = Session.ID.create()
        const orphan = Session.ID.create()
        const clip = path.join(root, "clip.mov")
        const shot = path.join(root, "shot-one.png")
        const legacy = path.join(root, "old.png")
        const fenced = path.join(directory, "fenced.png")
        const take = path.join(root, "take.mov")

        const result = yield* Effect.promise(async () => {
          await fs.mkdir(directory)
          await Promise.all([
            fs.writeFile(clip, "video"),
            fs.writeFile(shot, "image"),
            fs.writeFile(legacy, "image"),
            fs.writeFile(fenced, "image"),
            fs.writeFile(take, "video"),
          ])
          const template = await client.session.create({ title: "Edges", location: { directory } })
          const messages: SessionMessageInfo[] = [
            {
              id: "msg_a",
              type: "user",
              text: "Cut this",
              // Desktop sends a video as a path on the server rather than inline bytes.
              metadata: {
                displayText: "Cut this",
                comments: [],
                attachments: [{ name: "clip.mov", mime: "video/quicktime", path: clip }, { name: "broken" }],
              },
              time: created,
            },
            {
              id: "msg_b",
              type: "synthetic",
              text: `Image request finished. Saved image: ${legacy} (test/image).`,
              metadata: { source: "experimental_image_generate", state: "completed" },
              time: created,
            },
            {
              id: "msg_c",
              type: "assistant",
              agent: "build",
              model: { providerID: "test", id: "test" },
              content: [
                // Read twice: one file, one key, kept current at its path.
                {
                  type: "tool",
                  id: "call_r1",
                  name: "read",
                  executed: true,
                  state: {
                    status: "completed",
                    input: { path: shot },
                    content: [{ type: "file", uri: `data:image/png;base64,${png}`, mime: "image/png" }],
                  },
                  time: { created: 110, ran: 111, completed: 112 },
                },
                {
                  type: "tool",
                  id: "call_r2",
                  name: "read",
                  executed: true,
                  state: {
                    status: "completed",
                    input: { path: shot },
                    content: [{ type: "file", uri: `data:image/png;base64,${png}`, mime: "image/png" }],
                  },
                  time: { created: 110, ran: 111, completed: 112 },
                },
                // A failed call's output is left out.
                {
                  type: "tool",
                  id: "call_failed",
                  name: "read",
                  executed: true,
                  state: {
                    status: "error",
                    input: { path: fenced },
                    error: { type: "unknown", message: "nope" },
                    content: [{ type: "file", uri: `data:image/gif;base64,${gif}`, mime: "image/gif" }],
                  },
                  time: { created: 110, ran: 111, completed: 112 },
                },
                {
                  type: "text",
                  // A file:// URL in prose, a name too long for the filesystem, and a file only a code block names.
                  text: [
                    `Here it is: ${pathToFileURL(shot).href}`,
                    `Not ${"a".repeat(300)}.png.`,
                    FENCE + "sh",
                    `open ${fenced}`,
                    FENCE,
                  ].join("\n"),
                },
              ],
              finish: "stop",
              time: { created: 110, completed: 120 },
            },
            {
              id: "msg_f",
              type: "user",
              text: "And this",
              // A malformed first entry, and no inline files.
              metadata: { attachments: ["broken", { name: "take.mov", mime: "video/quicktime", path: take }] },
              time: created,
            },
          ]
          await client.experimental.session.import({
            info: { ...template, id: sessionID },
            location: { directory },
            messages,
          })
          await client.experimental.session.import({
            info: { ...template, id: orphan },
            location: { directory },
            messages: [
              {
                id: "msg_d",
                type: "user",
                text: "Old",
                files: [{ data: png, mime: "image/png", source: inline }],
                time: created,
              },
              {
                id: "msg_e",
                type: "assistant",
                agent: "build",
                model: { providerID: "test", id: "test" },
                content: [{ type: "text", text: "See \`clip.mov\`" }],
                finish: "stop",
                time: { created: 110, completed: 120 },
              },
            ],
          })
          const db = new Database(database)
          // Its directory is gone: what the database holds still lists, and the files it named don't.
          db.run("UPDATE session_v2 SET directory = ? WHERE id = ?", [
            path.join(root, "gone").replaceAll("\\", "/"),
            orphan,
          ])
          db.close()
          return {
            edges: await client.experimental.session.asset({ sessionID, distinct: true }),
            orphaned: await client.experimental.session.asset({ sessionID: orphan }),
          }
        })

        expect(
          result.edges.data.map((asset) => [asset.id, asset.source, asset.type, asset.path, asset.text ?? null]),
        ).toEqual([
          ["msg_a:attachment:0", "user", "video", clip, null],
          ["msg_b:generated:0", "generated", "image", legacy, null],
          ["msg_c:tool:call_r1:0", "tool", "image", shot, null],
          ["msg_f:attachment:1", "user", "video", take, null],
        ])
        expect(result.edges.data.at(-2)).toMatchObject({ key: `file:local:${shot}`, environmentID: "local" })
        expect(result.orphaned.data.map((asset) => [asset.id, asset.key])).toEqual([["msg_d:file:0", sha(png)]])
      })
    }),
)

it.live("indexes documents users attach, read reads, write writes and replies name, and no text file", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-documents-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: path.join(root, "opencode.db") },
        config: { directory: root, project: false, content: JSON.stringify({ experimental: { session_asset: true } }) },
        models: { fetch: false },
        fs: { filewatcher: false },
      })
      const client = OpenCode.make({
        baseUrl: "http://opencode.local",
        fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
          preconnect: fetch.preconnect,
        }),
      })
      const sessionID = Session.ID.create()
      const at = (...parts: string[]) => path.join(directory, ...parts)
      const pdf = Buffer.from("%PDF-1.7").toString("base64")
      const docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
      const tool = (
        id: string,
        name: string,
        input: Record<string, string>,
        content: SessionMessageToolStateCompleted["content"],
      ) => ({
        type: "tool" as const,
        id,
        name,
        executed: true,
        state: { status: "completed" as const, input, content },
        time: { created: 110, ran: 111, completed: 112 },
      })

      const result = yield* Effect.promise(async () => {
        await fs.mkdir(at("out"), { recursive: true })
        await fs.mkdir(at("src"))
        await Promise.all(
          ["spec.odt", "plan.docx", "paper.pdf", "out/summary.docx", "slides.pptx", "letter.rtf"]
            .concat(["draft.rtf", "logo.svg", "notes.md", "todo.txt", "src/app.ts", "fake.png"])
            .map((file) => fs.writeFile(at(file), "bytes")),
        )
        const template = await client.session.create({ title: "Documents", location: { directory } })
        const messages: SessionMessageInfo[] = [
          {
            id: "msg_a",
            type: "user",
            text: "Read these",
            files: [
              { data: pdf, mime: "application/pdf", source: inline, name: "brief.pdf" },
              { data: pdf, mime: "text/markdown", source: inline, name: "notes.md" },
              {
                data: pdf,
                mime: "application/vnd.oasis.opendocument.text",
                source: { type: "uri", uri: pathToFileURL(at("spec.odt")).href },
              },
              { data: png, mime: "image/png", source: inline, name: "shot.png" },
              { data: png, mime: "text/plain", source: inline, name: "inline.svg" },
            ],
            metadata: {
              attachments: [
                { name: "plan.docx", mime: docx, path: at("plan.docx") },
                // Desktop sends text-like files by path as text/plain.
                { name: "draft.rtf", mime: "text/plain", path: at("draft.rtf") },
                { name: "logo.svg", mime: "text/plain", path: at("logo.svg") },
                { name: "notes.md", mime: "text/plain", path: at("notes.md") },
                { name: "todo.txt", mime: "text/plain", path: at("todo.txt") },
                { name: "app.ts", mime: "text/plain", path: at("src/app.ts") },
                { name: "fake.png", mime: "text/plain", path: at("fake.png") },
              ],
            },
            time: created,
          },
          {
            id: "msg_b",
            type: "assistant",
            agent: "build",
            model: { providerID: "test", id: "test" },
            content: [
              tool("call_pdf", "read", { path: at("paper.pdf") }, [
                { type: "text", text: "PDF read successfully" },
                { type: "file", uri: `data:application/pdf;base64,${pdf}`, mime: "application/pdf", name: "paper.pdf" },
              ]),
              tool("call_md", "read", { path: at("notes.md") }, [{ type: "text", text: "# Notes" }]),
              // Only `read` reads the file at its path.
              tool("call_grep", "grep", { path: at("letter.rtf") }, [{ type: "text", text: "Hi" }]),
              tool("call_doc", "write", { path: "out/summary.docx", content: "" }, [{ type: "text", text: "Wrote" }]),
              tool("call_ts", "write", { path: "src/app.ts", content: "" }, [{ type: "text", text: "Wrote" }]),
              { type: "text", text: "See `slides.pptx`, `notes.md`, todo.txt and `src/app.ts`." },
            ],
            finish: "stop",
            time: { created: 110, completed: 120 },
          },
          {
            id: "msg_c",
            type: "assistant",
            agent: "build",
            model: { providerID: "test", id: "test" },
            // Read as text, and named nowhere else.
            content: [tool("call_rtf", "read", { path: at("letter.rtf") }, [{ type: "text", text: "{\\rtf1 Hi}" }])],
            finish: "stop",
            time: { created: 110, completed: 120 },
          },
        ]
        await client.experimental.session.import({
          info: { ...template, id: sessionID },
          location: { directory },
          messages,
        })
        return {
          all: await client.experimental.session.asset({ sessionID }),
          documents: await client.experimental.session.asset({ sessionID, type: ["document"], counts: true }),
        }
      })

      expect(result.all.data.map((asset) => [asset.id, asset.source, asset.type, asset.mime, asset.key])).toEqual([
        ["msg_a:file:0", "user", "document", "application/pdf", sha(pdf)],
        ["msg_a:file:2", "user", "document", "application/vnd.oasis.opendocument.text", `file:local:${at("spec.odt")}`],
        ["msg_a:file:3", "user", "image", "image/png", sha(png)],
        ["msg_a:attachment:0", "user", "document", docx, `file:local:${at("plan.docx")}`],
        ["msg_a:attachment:1", "user", "document", "application/rtf", `file:local:${at("draft.rtf")}`],
        ["msg_a:attachment:2", "user", "image", "image/svg+xml", `file:local:${at("logo.svg")}`],
        ["msg_b:tool:call_pdf:1", "tool", "document", "application/pdf", `file:local:${at("paper.pdf")}`],
        ["msg_b:written:call_doc", "written", "document", docx, `file:local:${at("out", "summary.docx")}`],
        [
          "msg_b:text:0:0",
          "reply",
          "document",
          "application/vnd.openxmlformats-officedocument.presentationml.presentation",
          `file:local:${at("slides.pptx")}`,
        ],
        ["msg_c:read:call_rtf", "tool", "document", "application/rtf", `file:local:${at("letter.rtf")}`],
      ])
      expect(result.all.data.find((asset) => asset.id === "msg_c:read:call_rtf")).toMatchObject({
        callID: "call_rtf",
        name: "letter.rtf",
        path: at("letter.rtf"),
      })
      expect(result.documents.data.map((asset) => asset.id)).toEqual(
        result.all.data.filter((asset) => asset.type === "document").map((asset) => asset.id),
      )
      // Counts leave the type filter out, for every tab's badge.
      expect(result.documents.counts).toEqual({ image: 2, video: 0, audio: 0, document: 8 })
    })
  }),
)
it.live("keeps what it found while a session's environment can't be checked, and shows bytes meanwhile", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-cold-")).path
    const directory = path.join(root, "project")
    const database = path.join(root, "opencode.db")
    const shot = path.join(directory, "shot.png")
    const warm = Session.ID.create()
    const cold = Session.ID.create()
    // Each run is its own server, as after a restart, so the second indexes every session again.
    const serve = <A>(run: (client: ReturnType<typeof OpenCode.make>) => Promise<A>) =>
      Effect.scoped(
        Effect.gen(function* () {
          const handler = yield* ServerFetch.make({
            app: { version: "test" },
            database: { path: database },
            config: {
              directory: root,
              project: false,
              content: JSON.stringify({ experimental: { session_asset: true } }),
            },
            models: { fetch: false },
            fs: { filewatcher: false },
          })
          const client = OpenCode.make({
            baseUrl: "http://opencode.local",
            fetch: Object.assign(
              (input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)),
              { preconnect: fetch.preconnect },
            ),
          })
          return yield* Effect.promise(() => run(client))
        }),
      )
    const messages = (prefix: string): SessionMessageInfo[] => [
      {
        id: `${prefix}_a`,
        type: "user",
        text: "Look",
        files: [{ data: png, mime: "image/png", source: { type: "uri", uri: pathToFileURL(shot).href } }],
        time: created,
      },
      {
        id: `${prefix}_b`,
        type: "assistant",
        agent: "build",
        model: { providerID: "test", id: "test" },
        content: [
          {
            type: "tool",
            id: `${prefix}_read`,
            name: "read",
            executed: true,
            state: {
              status: "completed",
              input: { path: shot },
              content: [{ type: "file", uri: `data:image/gif;base64,${gif}`, mime: "image/gif" }],
            },
            time: { created: 110, ran: 111, completed: 112 },
          },
          { type: "text", text: "Read `shot.png`" },
        ],
        finish: "stop",
        time: { created: 110, completed: 120 },
      },
    ]
    const summary = (list: { data: ReadonlyArray<{ id: string; key: string }> }) =>
      list.data.map((asset) => [asset.id, asset.key])

    const before = yield* serve(async (client) => {
      await fs.mkdir(directory)
      await fs.writeFile(shot, "image")
      const template = await client.session.create({ title: "Cold", location: { directory } })
      for (const [id, prefix] of [
        [warm, "msg_w"],
        [cold, "msg_c"],
      ] as const)
        await client.experimental.session.import({
          info: { ...template, id },
          location: { directory },
          messages: messages(prefix),
        })
      const listed = await client.experimental.session.asset({ sessionID: warm })
      // Both now live in a sandbox this server can't reach.
      const db = new Database(database)
      db.run("UPDATE session_v2 SET workspace_id = ? WHERE id IN (?, ?)", ["wrk_missing", warm, cold])
      // And one of its messages is gone, as a revert committed elsewhere leaves it.
      db.run("DELETE FROM session_part WHERE message_id = ?", ["msg_w_b"])
      db.run("DELETE FROM session_message WHERE id = ?", ["msg_w_b"])
      db.close()
      return listed
    })
    const after = yield* serve(async (client) => ({
      warm: await client.experimental.session.asset({ sessionID: warm }),
      cold: await client.experimental.session.asset({ sessionID: cold }),
    }))

    const file = `file:local:${shot}`
    expect(summary(before)).toEqual([
      ["msg_w_a:file:0", file],
      ["msg_w_b:tool:msg_w_read:0", file],
    ])
    // The bytes it showed, not the file's.
    expect(before.data[1]?.bytes).toBe(Buffer.from(gif, "base64").length)
    // Unchecked, what was found at a path stays rather than falling back to the bytes, unless its message is gone.
    expect(summary(after.warm)).toEqual([["msg_w_a:file:0", file]])
    // Never checked, what has bytes shows them, keyed by their hash; a mention with no bytes waits.
    expect(summary(after.cold)).toEqual([
      ["msg_c_a:file:0", sha(png)],
      ["msg_c_b:tool:msg_c_read:0", sha(gif)],
    ])
  }),
)

it.live("answers 503 while the session_asset flag is off", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-session-asset-off-")).path
    yield* Effect.gen(function* () {
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: path.join(root, "opencode.db") },
        config: { directory: root, project: false, content: "{}" },
        models: { fetch: false },
        fs: { filewatcher: false },
      })
      const response = yield* Effect.promise(() =>
        handler(new Request(`http://opencode.local/api/experimental/session/${Session.ID.create()}/asset`)),
      )
      expect(response.status).toBe(503)
    })
  }),
)

test("reads a Windows server's file: URLs as its own paths", () => {
  const drafts = SessionAsset.extract(
    {
      id: SessionMessage.ID.make("msg_w"),
      type: "user",
      text: "Look",
      files: [{ data: png, mime: "image/png", source: { type: "uri", uri: "file:///C:/proj/out/a.png" } }],
      time: { created: DateTime.makeUnsafe(0) },
    },
    "C:\\proj",
  )
  expect(drafts.map((draft) => draft.candidates)).toEqual([["C:\\proj\\out\\a.png"]])
})

const decodeMessage = Schema.decodeUnknownSync(SessionMessage.Info)
const reply = (content: ReadonlyArray<unknown>) =>
  decodeMessage({
    id: "msg_r",
    type: "assistant",
    agent: "build",
    model: { providerID: "test", id: "test" },
    content,
    finish: "stop",
    time: { created: 110, completed: 120 },
  })
// A call still running when its content is undefined.
const call = (id: string, content?: ReadonlyArray<unknown>) => ({
  type: "tool",
  id,
  name: "render",
  executed: true,
  state: content ? { status: "completed", input: {}, content } : { status: "running", input: {}, metadata: {} },
  time: { created: 110 },
})
test("uses the environment home for tool paths and never roots a machine path in the project", () => {
  const written = (path: string) => ({
    ...call(path),
    name: "write",
    state: { status: "completed", input: { path }, content: [{ type: "text", text: "done" }] },
  })
  const message = reply([written("~/report.rtf"), written("gpu:/out/report.rtf")])
  expect(SessionAsset.extract(message, "/project", "/home/user").map((item) => item.candidates)).toEqual([
    ["/home/user/report.rtf"],
  ])
  expect(SessionAsset.extract(message, "/project")).toEqual([])
})

const image = (uri: string) => ({ type: "file", uri, mime: "image/png" })
const notice = (text: string) =>
  decodeMessage({
    id: "msg_n",
    type: "synthetic",
    text,
    metadata: { source: "generate_image", state: "completed" },
    time: created,
  })

test("names nothing for a malformed media: URI a tool returns", () => {
  const hash = "a".repeat(64)
  const drafts = SessionAsset.extract(reply([call("call_a", [image("media:oops"), image(`media:${hash}`)])]), "/proj")
  expect(drafts.map((draft) => [draft.slot, draft.hash])).toEqual([["tool:call_a:1", hash]])
})

test("keeps each asset's position while parallel calls complete out of order", () => {
  const shown = image(`data:image/png;base64,${png}`)
  const text = { type: "text", text: "See `a.png`" }
  const positions = (content: ReadonlyArray<unknown>) =>
    Object.fromEntries(SessionAsset.extract(reply(content), "/proj").map((draft) => [draft.slot, draft.position]))
  const first = positions([call("c1"), call("c2", [shown]), text])
  const both = positions([call("c1", [shown]), call("c2", [shown]), text])
  expect(both["tool:c2:0"]).toBe(first["tool:c2:0"]!)
  expect(both["text:0:0"]).toBe(first["text:0:0"]!)
  expect(both["tool:c1:0"]!).toBeLessThan(both["tool:c2:0"]!)
  expect(both["tool:c2:0"]!).toBeLessThan(both["text:0:0"]!)
})

test("checks no path on another host, whatever names it, unless the session's folder is there", () => {
  const share = "file:////evil/share/a.png"
  const user = decodeMessage({
    id: "msg_u",
    type: "user",
    text: "Look",
    files: [{ data: png, mime: "image/png", source: { type: "uri", uri: share } }],
    metadata: {
      attachments: [
        { name: "a.png", mime: "image/png", path: "\\\\evil\\share\\a.png" },
        { name: "b.png", mime: "image/png", path: "out\\b.png" },
      ],
    },
    time: created,
  })
  const candidates = (message: Parameters<typeof SessionAsset.extract>[0], directory: string) =>
    SessionAsset.extract(message, directory).map((draft) => [draft.slot, draft.candidates])
  // The file keeps its bytes, and the attachment on the other host shows nothing.
  expect(candidates(user, "C:\\proj")).toEqual([
    ["file:0", undefined],
    ["attachment:1", ["C:\\proj\\out\\b.png"]],
  ])
  expect(candidates(user, "\\\\nas\\share\\proj")).toEqual([
    ["file:0", undefined],
    ["attachment:1", ["\\\\nas\\share\\proj\\out\\b.png"]],
  ])
  // A session at the root of a POSIX server isn't on another host, so a path that is isn't checked. (POSIX reads
  // `//evil` in a file: URL as the folder /evil.)
  expect(candidates(user, "/")).toEqual([
    ["file:0", ["/evil/share/a.png"]],
    ["attachment:1", ["/out\\b.png"]],
  ])
  expect(
    candidates(
      reply([call("call_a", [image(share)]), { type: "text", text: "At \\\\evil\\share\\c.png" }]),
      "C:\\proj",
    ),
  ).toEqual([])
  expect(candidates(notice("Image request finished. Saved image: //evil/share/d.png (test/image)."), "/proj")).toEqual(
    [],
  )
})

test("reads every file a generated-image notice saved, also when it stopped early", () => {
  const saved = (text: string) => SessionAsset.extract(notice(text), "/proj").map((draft) => draft.candidates)
  expect(
    saved(
      "Image request finished. Saved 2 images: /o/a.png, /o/b (1).png (test/image).\nUse the read tool on these paths to view the images.",
    ),
  ).toEqual([["/o/a.png"], ["/o/b (1).png"]])
  expect(
    saved(
      "Saved 1 of 2 images: /o/a.png (test/image); stopped at /o/b.png: disk full (28).\nUse the read tool on the saved path to view the image.",
    ),
  ).toEqual([["/o/a.png"]])
  expect(saved("Image request finished. Saved image: /o/c (copy).png (test/image).")).toEqual([["/o/c (copy).png"]])
})

test("takes a generated file with a document's name for the media the notice says it saved", () => {
  expect(
    SessionAsset.extract(notice("Image request finished. Saved image: /o/a.pdf (test/image)."), "/proj").map(
      (draft) => [draft.type, draft.mime],
    ),
  ).toEqual([["image", "image/png"]])
})
