import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode, type SessionMessageInfo } from "@opencode/client"
import { Session } from "@opencode/schema/session"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const serve = Effect.fnUntraced(function* (root: string) {
  const handler = yield* ServerFetch.make({
    app: { version: "test" },
    database: { path: path.join(root, "opencode.db") },
    config: { directory: root, project: false, content: JSON.stringify({ experimental: { step_undo: true } }) },
    models: { fetch: false },
    fs: { filewatcher: false },
  })
  return OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })
})

const model = { providerID: "fixture", id: "fixture" }

const step = (id: string, created: number, content: SessionMessageInfo[]): SessionMessageInfo =>
  ({
    id,
    type: "assistant",
    agent: "build",
    model,
    finish: "stop",
    time: { created, completed: created },
    content,
  }) as unknown as SessionMessageInfo

const tool = (id: string, name: string) =>
  ({
    type: "tool",
    id,
    name,
    time: { created: 0, completed: 1 },
    state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }], metadata: {} },
  }) as unknown as SessionMessageInfo

const text = (value: string) => ({ type: "text", text: value }) as unknown as SessionMessageInfo

it.live("previews a step rollback over HTTP without changing the session", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-revert-step-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const client = yield* serve(root)
      const sessionID = Session.ID.create()

      yield* Effect.promise(async () => {
        await fs.mkdir(directory, { recursive: true })
        const template = await client.session.create({ title: "Steps", location: { directory } })
        await client.experimental.session.import({
          info: { ...template, id: sessionID },
          location: { directory },
          messages: [
            { id: "msg_1", type: "user", text: "fix the failing test", time: { created: 1 } } as SessionMessageInfo,
            step("msg_2", 2, [tool("call_2", "read")]),
            step("msg_3", 3, [text("The failure is in the parser.")]),
            step("msg_4", 4, [tool("call_4a", "edit"), tool("call_4b", "websearch")]),
            step("msg_5", 5, [text("Fixed it.")]),
          ],
        })
      })

      const preview = yield* Effect.promise(() =>
        client.experimental.session.revert.preview({ sessionID, messageID: "msg_4" }),
      )
      expect(preview.kind).toBe("assistant")
      expect(preview.mode).toBe("files")
      expect(preview.target?.ordinal).toBe(3)
      expect(preview.target?.total).toBe(4)
      expect(preview.messages.steps).toBe(2)
      expect(preview.steps.map((item) => item.messageID)).toEqual(["msg_4", "msg_5"])
      expect(preview.steps[0]?.summary).toBe("edit, websearch")
      expect(preview.tools).toMatchObject({ total: 2, edits: 1, external: 1 })
      // A network tool is named as something the rollback cannot undo.
      expect(preview.warnings.map((warning) => warning.code)).toContain("external-side-effects")
      expect(preview.head).toBe("msg_5")
      expect(preview.running).toBe(false)

      // The preview is a read: the session still holds every message and no revert is staged.
      const after = yield* Effect.promise(() => client.session.get({ sessionID }))
      expect(after.revert).toBeUndefined()
      const messages = yield* Effect.promise(() => client.message.list({ sessionID }))
      expect(messages.data.map((message) => message.id).sort()).toEqual([
        "msg_1",
        "msg_2",
        "msg_3",
        "msg_4",
        "msg_5",
      ])

      // Asking for context-only reports the same steps with no file work.
      const contextOnly = yield* Effect.promise(() =>
        client.experimental.session.revert.preview({ sessionID, messageID: "msg_4", files: false }),
      )
      expect(contextOnly.mode).toBe("context")
      expect(contextOnly.files).toEqual([])
      expect(contextOnly.messages.steps).toBe(2)

      // Staging at the same step is what actually discards it, and /redo restores it.
      yield* Effect.promise(() => client.session.revert.stage({ sessionID, messageID: "msg_4" }))
      expect((yield* Effect.promise(() => client.session.get({ sessionID }))).revert?.messageID).toBe("msg_4")
      yield* Effect.promise(() => client.session.revert.clear({ sessionID }))
      expect((yield* Effect.promise(() => client.session.get({ sessionID }))).revert).toBeUndefined()
    }).pipe(Effect.scoped)
  }),
)

it.live("reports a missing boundary as not found rather than reverting something else", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-revert-step-missing-")).path
    yield* Effect.gen(function* () {
      const directory = path.join(root, "project")
      const client = yield* serve(root)
      yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))
      const created = yield* Effect.promise(() => client.session.create({ title: "Steps", location: { directory } }))
      const failure = yield* Effect.promise(() =>
        client.experimental.session.revert
          .preview({ sessionID: created.id, messageID: "msg_missing" })
          .then(
            () => undefined,
            (error: unknown) => error,
          ),
      )
      expect(failure).toBeDefined()
    }).pipe(Effect.scoped)
  }),
)
