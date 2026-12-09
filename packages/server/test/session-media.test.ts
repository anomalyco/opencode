import { Database as Sqlite } from "bun:sqlite"
import { createHash } from "node:crypto"
import fs from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { expect } from "bun:test"
import { OpenCode, type SessionMediaItem, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
const gif = "R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="
const hash = (base64: string) => createHash("sha256").update(Buffer.from(base64, "base64")).digest("hex")
const media = (base64: string) => `media:${hash(base64)}`
const created = { created: 100 }
const inline = { type: "inline" } as const

const user = (id: string, files: Extract<SessionMessageInfo, { type: "user" }>["files"]): SessionMessageInfo => ({
  id,
  type: "user",
  text: "Look",
  files,
  time: created,
})

it.live("lists a session's media without inline bytes, before its staged revert and without queued prompts", () =>
  Effect.gen(function* () {
    // Acquired first so it is removed after the server below is released; Windows can't delete an open db.
    const root = (yield* tmpdirScoped("opencode-session-media-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const database = path.join(root, "opencode.db")
      const handler = yield* ServerFetch.make({
        app: { version: "test" },
        database: { path: database },
        // Its own global config directory, so the developer's global config can't add remote MCP servers. With
        // media_blob on, files are stored as `media:` refs.
        config: { directory: root, project: false, content: JSON.stringify({ experimental: { media_blob: true } }) },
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
      const mention = { start: 0, end: 9, text: "[Image 1]" }

      const items = yield* Effect.promise(async () => {
        await fs.mkdir(directory)
        await Promise.all([
          fs.writeFile(path.join(directory, "clip.mp4"), "video"),
          fs.writeFile(path.join(root, "outside.mp4"), "video"),
        ])
        const template = await client.session.create({ title: "Media", location: { directory } })
        await client.experimental.session.import({
          info: { ...template, id: sessionID },
          location: { directory },
          messages: [
            user("msg_a", [
              { data: png, mime: "image/png", source: inline, name: "shot.png", mention },
              // The same pasted image again shows once.
              { data: png, mime: "image/png", source: inline, name: "shot.png", mention },
              {
                data: gif,
                mime: "video/mp4",
                source: { type: "uri", uri: "file:///videos/demo.mp4" },
                name: "demo.mp4",
              },
              { data: gif, mime: "text/plain", source: inline, name: "notes.txt" },
            ]),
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
                  type: "text",
                  // A name too long for the filesystem names no file, and fails nothing.
                  text: `Rendered \`clip.mp4\`, not missing.mp4, ../outside.mp4, ${root}/outside.mp4 or ${"a".repeat(300)}.mp4.`,
                },
                { type: "text", text: "Again: clip.mp4" },
              ],
              finish: "stop",
              time: { created: 110, completed: 120 },
            },
            {
              id: "msg_c",
              type: "synthetic",
              text: "Saved image: /generated/cat.png (1 KB).",
              metadata: { source: "generate_image", state: "completed" },
              time: created,
            },
            user("msg_d", [{ data: gif, mime: "image/gif", source: inline }]),
          ],
        })
        const db = new Sqlite(database)
        // Inline, as rows written before media_blob are; queued before msg_d was sent, so its ID sorts earlier while
        // it was delivered later.
        db.run(
          "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES ('msg_ca', ?, 'user', 6, 100, 100, ?)",
          [
            sessionID,
            JSON.stringify({ text: "Late", files: [{ data: gif, mime: "image/gif", source: inline }], time: created }),
          ],
        )
        const steered = await client.session.prompt({
          sessionID,
          text: "Steer",
          files: [{ uri: `data:image/png;base64,${png}` }],
          delivery: "steer",
          resume: false,
        })
        await client.session.prompt({
          sessionID,
          text: "Queue",
          files: [{ uri: `data:image/gif;base64,${gif}` }],
          delivery: "queue",
          resume: false,
        })
        const before = await client.experimental.session.media({ sessionID })
        db.run("UPDATE session_v2 SET revert = ? WHERE id = ?", [JSON.stringify({ messageID: "msg_d" }), sessionID])
        const after = await client.experimental.session.media({ sessionID })
        // A session whose directory is gone, so its Location can't start, still lists what the database holds, and its
        // replies name no video.
        const orphan = Session.ID.create()
        await client.experimental.session.import({
          info: { ...template, id: orphan },
          location: { directory },
          messages: [
            user("msg_e", [{ data: png, mime: "image/png", source: inline }]),
            {
              id: "msg_f",
              type: "synthetic",
              text: "Saved image: /generated/old.png (1 KB).",
              metadata: { source: "experimental_image_generate", state: "completed" },
              time: created,
            },
            {
              id: "msg_g",
              type: "assistant",
              agent: "build",
              model: { providerID: "test", id: "test" },
              content: [{ type: "text", text: "Rendered clip.mp4" }],
              finish: "stop",
              time: { created: 110, completed: 120 },
            },
          ],
        })
        db.run("UPDATE session_v2 SET directory = ? WHERE id = ?", [
          path.join(root, "gone").replaceAll("\\", "/"),
          orphan,
        ])
        db.close()
        const orphaned = await client.experimental.session.media({ sessionID: orphan })
        const missing = await handler(
          new Request(`http://opencode.local/api/experimental/session/${Session.ID.create()}/media`),
        )
        return { before, after, orphaned, steered: steered.id, missing: missing.status }
      })

      const reverted: SessionMediaItem[] = [
        {
          id: "msg_a:file:0",
          messageID: "msg_a",
          kind: "image",
          mime: "image/png",
          name: "shot.png",
          uri: media(png),
        },
        {
          id: "msg_a:file:2",
          messageID: "msg_a",
          kind: "video",
          mime: "video/mp4",
          name: "demo.mp4",
          source: "file:///videos/demo.mp4",
          uri: media(gif),
        },
        { id: "msg_b:tool:call_read:1", messageID: "msg_b", kind: "image", mime: "image/gif", uri: media(gif) },
        {
          id: "msg_b:text:0:0",
          messageID: "msg_b",
          kind: "video",
          mime: "video/mp4",
          name: "clip.mp4",
          uri: pathToFileURL(path.join(directory, "clip.mp4")).href,
        },
        {
          id: "msg_c:generated",
          messageID: "msg_c",
          kind: "image",
          mime: "image/png",
          name: "cat.png",
          uri: "file:///generated/cat.png",
        },
      ]
      expect(items.before).toEqual([
        ...reverted,
        { id: "msg_d:file:0", messageID: "msg_d", kind: "image", mime: "image/gif", uri: media(gif) },
        // An inline file is described by its bytes' hash, the one a `media:` ref names.
        { id: "msg_ca:file:0", messageID: "msg_ca", kind: "image", mime: "image/gif", contentHash: hash(gif) },
        {
          id: `${items.steered}:file:0`,
          messageID: items.steered,
          kind: "image",
          mime: "image/png",
          uri: media(png),
          pending: true,
        },
      ])
      expect(items.after).toEqual(reverted)
      expect(items.orphaned).toEqual([
        { id: "msg_e:file:0", messageID: "msg_e", kind: "image", mime: "image/png", uri: media(png) },
        {
          id: "msg_f:generated",
          messageID: "msg_f",
          kind: "image",
          mime: "image/png",
          name: "old.png",
          uri: "file:///generated/old.png",
        },
      ])
      expect(items.missing).toBe(404)
    })
  }),
)
