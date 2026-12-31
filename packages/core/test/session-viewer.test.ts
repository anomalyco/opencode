import { describe, expect, test } from "bun:test"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { SessionBlob } from "@opencode/core/session/blob"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionViewer } from "@opencode/core/session/viewer"
import { SessionView } from "@opencode/schema/session-view"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Effect, Layer, Schema } from "effect"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { it } from "./lib/effect"

const decode = Schema.decodeUnknownSync(SessionMessage.MediaInfo)
const encode = Schema.encodeSync(SessionView.Message)
const time = { created: 1, ran: 2, completed: 3 }

const assistantJson = {
  id: "msg_1",
  type: "assistant",
  agent: "build",
  model: { id: "model", providerID: "provider" },
  time: { created: 1 },
}
const assistant = (content: unknown[]) => decode({ ...assistantJson, content })
/** A message as a page has it. */
const encoded = (value: unknown, limit?: number) => {
  const text = SessionViewer.encode(decode(value), 1, undefined, limit)
  if (limit !== undefined) expect(Buffer.byteLength(text)).toBeLessThanOrEqual(limit)
  return JSON.parse(text)
}

/** A tool part as a client receives it. */
const row = (name: string, state: Record<string, unknown>) => {
  const message = encode(
    SessionViewer.message(assistant([{ type: "tool", id: "call_1", name, native: { secret: "x" }, state, time }]), 4),
  )
  if (message.type !== "assistant") throw new Error("not an assistant message")
  const part = message.content[0]!
  if (part.type !== "tool") throw new Error("not a tool")
  const { detailRevision, time: _, id, ...rest } = part
  expect(id).toBe("call_1")
  expect(detailRevision).toHaveLength(22)
  return rest
}
const done = (input: unknown, metadata: unknown = {}, output = "out\nput\n") => ({
  status: "completed",
  input,
  metadata,
  content: [{ type: "text", text: output }],
})
const long = "x".repeat(5000)
const huge = "é".repeat(100_000)

describe("tool summaries", () => {
  test("shell keeps the whole command until it has finished", () => {
    const command = `cat <<EOF\n${long}\nEOF`
    expect(row("shell", { status: "running", input: { command }, metadata: { shellID: "sh_1" } })).toMatchObject({
      status: "running",
      shellID: "sh_1",
      subtitle: "cat <<EOF",
      subtitleCut: true,
      detail: { type: "shell", command },
    })
    expect(row("shell", done({ command, workdir: "/w" }, { exit: 1, status: "exited", truncated: false }))).toEqual({
      type: "tool",
      name: "shell",
      status: "completed",
      subtitle: "cat <<EOF",
      subtitleCut: true,
      outputLines: 2,
      detail: { type: "shell", command: "cat <<EOF", commandCut: true, workdir: "/w", state: "exited", exit: 1 },
    })
    expect(row("bash", done({ command: "ls" }))).toMatchObject({ detail: { type: "shell", command: "ls" } })
    expect(row("bash", done({ command: "ls" })).detail).not.toHaveProperty("commandCut")
  })

  test("files name every path whole and leave bodies out", () => {
    const path = `/${"deep/".repeat(100)}file.ts`
    const file = { file: path, patch: long, additions: 3, deletions: 1, status: "modified" }
    expect(row("read", done({ path, offset: 5, limit: 10 }))).toMatchObject({
      path,
      subtitleCut: true,
      detail: { type: "read", offset: 5, limit: 10 },
    })
    expect(row("write", done({ path, content: "a\nb\n" }))).toMatchObject({ path, detail: { type: "write", lines: 2 } })
    const edit = row("edit", done({ path, oldString: long, newString: long }, { files: [file] }))
    expect(edit).toMatchObject({
      path,
      files: [{ path, status: "modified", additions: 3, deletions: 1, patch: true }],
      detail: { type: "edit" },
    })
    const patch = row("patch", done({ patchText: long }, { files: [file] }))
    expect(patch).toMatchObject({ path, detail: { type: "edit" } })
    for (const part of [edit, patch]) expect(JSON.stringify(part)).not.toContain("xxxx")
  })

  test("searches, web, skills and todos", () => {
    expect(
      row("grep", done({ pattern: "a", path: "/w", include: "*.ts" }, { matches: 7, truncated: true })),
    ).toMatchObject({
      path: "/w",
      subtitle: "a",
      detail: { type: "search", pattern: "a", include: "*.ts", count: 7, truncated: true },
    })
    expect(row("glob", done({ pattern: "**/*" }, { count: 2 }))).toMatchObject({ detail: { type: "search", count: 2 } })
    expect(row("webfetch", done({ url: "https://a.b/c" }))).toMatchObject({
      detail: { type: "web", url: "https://a.b/c" },
    })
    expect(row("websearch", done({ query: long }, { provider: "exa" }))).toMatchObject({
      detail: { type: "web", query: long.slice(0, 200), queryCut: true, provider: "exa" },
    })
    expect(row("skill", done({ id: "s" }, { name: "Skill", directory: "/s" }))).toMatchObject({
      subtitle: "Skill",
      detail: { type: "skill", id: "s", name: "Skill" },
    })
    expect(row("todowrite", done({ todos: [{ content: "do", status: "completed", priority: "high" }] }))).toMatchObject(
      {
        detail: { type: "todo", todos: [{ content: "do", status: "completed" }] },
      },
    )
  })

  test("subagents name their session and questions keep every option", () => {
    expect(
      row("subagent", {
        status: "running",
        input: { agent: "explore", description: "look", prompt: long },
        metadata: { sessionID: "ses_child", status: "running" },
      }),
    ).toMatchObject({ sessionID: "ses_child", detail: { type: "subagent", agent: "explore", description: "look" } })
    const questions = [{ question: "Which?", header: "Pick", options: [{ label: "A", description: "first" }] }]
    expect(row("question", done({ questions }, { answers: [["A"]] }))).toMatchObject({
      subtitle: "Which?",
      detail: { type: "question", questions, answers: [["A"]] },
    })
  })

  test("scripts merge repeats before shortening and count every call", () => {
    const read = (path: string) => ({ tool: "read", status: "completed", input: { path } })
    const part = row(
      "execute",
      done(
        { code: `// go\n${long}` },
        {
          toolCalls: [
            read(`/${long}/a`),
            read(`/${long}/a`),
            read(`/${long}/b`),
            { tool: "shell", status: "error", input: { command: "false" }, metadata: { shellID: "sh_2" } },
          ],
          error: true,
          files: [{ file: "/a", patch: long, additions: 1, deletions: 0, status: "added" }],
        },
      ),
    )
    expect(part.files).toEqual([{ path: "/a", status: "added", additions: 1, deletions: 0, patch: true }])
    expect(part.detail).toMatchObject({
      type: "script",
      total: 4,
      failed: 1,
      threw: true,
      code: "// go",
      codeCut: true,
      calls: [
        { tool: "read", count: 2, path: `/${long}/a` },
        { tool: "read", count: 1, path: `/${long}/b` },
        { tool: "shell", status: "error", count: 1, subtitle: "false", shellID: "sh_2" },
      ],
    })
    const many = row("execute", done({ code: "1" }, { toolCalls: Array.from({ length: 50 }, (_, i) => read(`/${i}`)) }))
    expect(many.detail).toMatchObject({ total: 50, callsCut: true })
    expect(many.detail.type === "script" && many.detail.calls).toHaveLength(20)
  })

  test("unknown tools show their first arguments, and MCP Apps everything", () => {
    expect(row("linear.create", done({ zeta: 1, title: long, body: { a: 1 }, alpha: "a" }))).toMatchObject({
      detail: {
        type: "plain",
        args: [
          { name: "alpha", value: "a" },
          { name: "body", value: '{"a":1}' },
          { name: "title", value: long.slice(0, 60), valueCut: true },
        ],
        argsCut: true,
      },
    })
    const mcpApp = { server: "s", resourceUri: "ui://x", structuredContent: { rows: [1, 2] } }
    expect(row("s.chart", done({ q: 1 }, { mcpApp })).detail).toEqual({ type: "app", app: mcpApp, input: { q: 1 } })
  })

  test("a name that every object has is an unknown tool's", () => {
    for (const name of ["toString", "constructor", "__proto__"]) {
      expect(row(name, done({ a: 1 }))).toMatchObject({ name, detail: { type: "plain" } })
      const script = row(
        "execute",
        done({ code: "1" }, { toolCalls: [{ tool: name, status: "completed", input: {} }] }),
      )
      expect(script.detail).toMatchObject({ type: "script", calls: [{ tool: name, count: 1 }] })
    }
  })

  test("media keeps its reference, never its bytes", () => {
    const uri = `media:${"a".repeat(64)}`
    const part = row("generate_image", {
      status: "completed",
      input: { prompt: "cat" },
      content: [
        { type: "file", uri, mime: "image/png", name: "cat.png" },
        { type: "file", uri: `data:image/png;base64,${"AAAA".repeat(1000)}`, mime: "image/png" },
        { type: "text", text: "[media unavailable: gone (1).png (image/png)]" },
        { type: "file", uri: "https://example.com/x.png", mime: "image/png" },
        { type: "file", uri: `media:${"A".repeat(64)}`, mime: "image/png" },
        { type: "file", uri: "data:image/png;base64,=", mime: "image/png" },
        { type: "file", uri: "data:image/png", mime: "image/png" },
      ],
    })
    expect(part.media).toEqual([
      { index: 0, mime: "image/png", name: "cat.png", ref: uri },
      { index: 1, mime: "image/png", bytes: 3000 },
      { index: 2, mime: "image/png", name: "gone (1).png", unavailable: true },
      { index: 3, mime: "image/png", unavailable: true },
      { index: 4, mime: "image/png", unavailable: true },
      { index: 5, mime: "image/png", bytes: 0 },
      { index: 6, mime: "image/png" },
    ])
  })

  test("failures say what kind they are", () => {
    const failed = (name: string, error: unknown) => row(name, { status: "error", input: {}, error })
    expect(failed("shell", { type: "tool.execution", message: `boom ${long}` })).toMatchObject({
      failure: "failed",
      error: `boom ${long}`.slice(0, 300),
      errorCut: true,
    })
    expect(failed("shell", { type: "permission.rejected", message: "no" })).toMatchObject({ failure: "denied" })
    expect(failed("shell", { type: "aborted", message: "The user declined this tool call" })).toMatchObject({
      failure: "denied",
    })
    expect(failed("question", { type: "aborted", message: "The user dismissed this question" })).toMatchObject({
      failure: "dismissed",
    })
    expect(failed("shell", { type: "aborted", message: "Interrupted" })).toMatchObject({ failure: "aborted" })
    for (const name of ["shell", "question"])
      expect(failed(name, { type: "tool.interrupted", message: "The location shut down" })).toMatchObject({
        failure: "aborted",
      })
  })

  test("survive input and metadata of any shape", () => {
    const odd = [null, 1, "x", [], [null, 1, "x", {}], {}, { a: null }]
    const keys = ["command", "path", "questions", "options", "todos", "code", "pattern", "url", "content", "agent"]
    const meta = ["toolCalls", "files", "answers", "exit", "count", "sessionID", "error", "status"]
    const names = ["shell", "read", "write", "edit", "grep", "webfetch", "skill", "subagent", "question", "todowrite"]
    for (const name of [...names, "execute", "other"])
      for (const value of odd)
        row(
          name,
          done(
            Object.fromEntries(keys.map((key) => [key, value])),
            Object.fromEntries(meta.map((key) => [key, value])),
          ),
        )
    expect(row("shell", { status: "streaming", input: '{"comm' })).toMatchObject({ status: "streaming" })
    const hugeCounts = row(
      "grep",
      done(
        { pattern: "x" },
        { count: 1e20, files: [{ file: "a.ts", additions: Number.MAX_SAFE_INTEGER + 1, deletions: 1e20 }] },
      ),
    )
    expect(hugeCounts.detail).toEqual({ type: "search", pattern: "x" })
    expect(hugeCounts.files).toEqual([{ path: "a.ts" }])
  })
})

describe("messages", () => {
  const view = (value: unknown) => encode(SessionViewer.message(decode(value), 9))

  test("text is whole, reasoning is a title, native state never appears", () => {
    const message = encode(
      SessionViewer.message(
        assistant([
          { type: "reasoning", text: `**Plan 🎉**\n${long}`, native: { encrypted: long }, time: { created: 1 } },
          { type: "text", text: long, native: { phase: "commentary", id: "native-id" } },
          { type: "reasoning", text: `${"y".repeat(119)}🎉 end` },
        ]),
        2,
      ),
    )
    expect(message).toMatchObject({
      seq: 2,
      content: [
        { type: "reasoning", title: "Plan 🎉", bytes: 5014 },
        { type: "text", text: long, phase: "commentary" },
        // Not cut through the middle of the emoji.
        { type: "reasoning", title: "y".repeat(119), titleCut: true },
      ],
    })
    expect(JSON.stringify(message)).not.toMatch(/native-id|encrypted/)
  })

  test("users keep text and files without bytes; notices keep their size", () => {
    expect(
      view({
        id: "msg_2",
        type: "user",
        text: long,
        files: [{ data: "AAAA", mime: "image/png", source: { type: "inline" }, name: "a.png" }],
        skills: [{ id: "s", name: "S", text: long }],
        metadata: { page: { url: "u" } },
        time: { created: 1 },
      }),
    ).toEqual({
      id: SessionMessage.ID.make("msg_2"),
      detailRevision: expect.any(String),
      seq: 9,
      type: "user",
      text: long,
      files: [{ index: 0, mime: "image/png", name: "a.png", source: { type: "inline" }, bytes: 3 }],
      skills: [{ id: "s", name: "S" }],
      metadata: { page: { url: "u" } },
      time: { created: 1 },
    } as never)
    expect(
      view({
        id: "msg_3",
        type: "synthetic",
        text: "é",
        description: "Shell finished",
        metadata: { source: "shell", exit: 0, output: long },
        time: { created: 1 },
      }),
    ).toMatchObject({ bytes: 2, metadata: { source: "shell", exit: 0 }, metadataCut: true })
  })
})

describe("a message too large to send whole", () => {
  const fits = (value: unknown) => encoded(value, 20_000)

  test("has its longest texts cut, with the revision that fetches them", () => {
    const user = { id: "msg_1", type: "user", text: huge, time: { created: 1 } }
    expect(fits(user)).toMatchObject({ textCut: true, detailRevision: expect.any(String) })
    const parts = [
      { type: "text", text: "short" },
      { type: "text", text: huge },
      {
        type: "tool",
        id: "c",
        name: "shell",
        state: { status: "running", input: { command: huge }, metadata: {} },
        time,
      },
    ]
    const message = fits({ ...assistantJson, content: parts })
    expect(message.content[0]).toMatchObject({ text: "short" })
    expect(message.content[0]).not.toHaveProperty("textCut")
    expect(message.content[1]).toMatchObject({ textCut: true })
    // Nobody may approve or read a running command that isn't whole without knowing.
    expect(message.content[2]).toMatchObject({ incomplete: true, detail: { commandCut: true } })
    const state = { status: "running", input: { code: huge }, metadata: {} }
    const script = fits({ ...assistantJson, content: [{ type: "tool", id: "c", name: "execute", state, time }] })
    expect(script.content[0]).toMatchObject({ incomplete: true, detail: { codeCut: true } })
  })

  test("loses whole summaries when there are too many", () => {
    const tool = (index: number) => ({
      type: "tool",
      id: `call_${index}`,
      name: "read",
      state: done({ path: `/${long}` }),
      time,
    })
    const some = fits({
      ...assistantJson,
      content: Array.from({ length: 40 }, (_, i) => tool(i)),
    })
    expect(some).toMatchObject({ content: expect.arrayContaining([expect.objectContaining({ incomplete: true })]) })
    const many = fits({
      ...assistantJson,
      content: Array.from({ length: 4000 }, (_, i) => tool(i)),
    })
    expect(many).toMatchObject({ content: [], incomplete: true })
    // Not cut through the middle of the emoji.
    const name = `${"n".repeat(255)}🎉${huge}`
    const named = fits({ ...assistantJson, content: [{ ...tool(1), name }] })
    expect(named.content[0].name).toBe("n".repeat(255))
    const notice = fits({ id: "msg_1", type: "synthetic", text: "hi", description: huge, time: { created: 1 } })
    expect(notice).toMatchObject({ incomplete: true })
    expect(notice).not.toHaveProperty("metadataCut")
    const nonFinite = encoded({
      id: "msg_1",
      type: "synthetic",
      text: "hi",
      metadata: { ok: 1, nan: NaN, inf: Infinity },
      time: { created: 1 },
    })
    expect(nonFinite).toMatchObject({ metadata: { ok: 1 }, metadataCut: true })
  })

  test("keeps the limit with an error of any size", () => {
    const error = { type: "provider", message: "Overloaded ".repeat(5000), response: { body: huge } }
    const failed = fits({
      ...assistantJson,
      content: [{ type: "text", text: "so far" }],
      error,
      time: { created: 1, completed: 2 },
    })
    expect(failed).toMatchObject({
      incomplete: true,
      content: [{ text: "so far" }],
      error: { type: "provider", message: expect.stringMatching(/^Overloaded/) },
    })
    const retrying = { ...assistantJson, content: [], retry: { attempt: 1, at: 5, error }, time: { created: 1 } }
    expect(fits(retrying)).toMatchObject({ incomplete: true, retry: { attempt: 1, error: { type: "provider" } } })
    const parts = Array.from({ length: 4000 }, () => ({ type: "text", text: "x" }))
    expect(fits({ ...assistantJson, content: parts, error })).toMatchObject({
      content: [],
      incomplete: true,
    })
  })
  test("is untouched below the limit", () => {
    const message = assistant([{ type: "text", text: long }])
    expect(JSON.parse(SessionViewer.encode(message, 1))).toEqual(
      JSON.parse(JSON.stringify(encode(SessionViewer.message(message, 1)))),
    )
  })
})

describe("detail revisions", () => {
  const user = (more: object) => ({ id: "msg_1", type: "user", text: "hi", time: { created: 1 }, ...more })
  const revisionOf = (value: unknown) => encoded(value).detailRevision

  test("are left out where the summary is already whole", () => {
    expect(encoded(user({}))).not.toHaveProperty("detailRevision")
    expect(encoded(user({ files: [], skills: [], agents: [{ name: "a" }], metadata: { a: 1 } }))).not.toHaveProperty(
      "detailRevision",
    )
    const [text] = encoded({ ...assistantJson, content: [{ type: "text", text: long }] }).content
    expect(text).toEqual({ type: "text", text: long })
  })

  test("name the detail of a user message with files or skills", () => {
    const file = { data: "AAAA", mime: "image/png", source: { type: "inline" } }
    for (const more of [{ files: [file] }, { skills: [{ id: "s", name: "S", text: long }] }]) {
      const value = user(more)
      expect(revisionOf(value)).toBe(SessionViewer.detail(decode(value), 0)!.detailRevision)
    }
  })

  test("appear on a text or user message once it is shortened or bared", () => {
    const cut = user({ text: huge })
    expect(encoded(cut, 20_000)).toMatchObject({
      textCut: true,
      detailRevision: SessionViewer.detail(decode(cut), 0)!.detailRevision,
    })
    const bared = user({ metadata: { page: huge } })
    expect(encoded(bared, 20_000)).toMatchObject({
      text: "hi",
      incomplete: true,
      detailRevision: SessionViewer.detail(decode(bared), 0)!.detailRevision,
    })
    const value = {
      ...assistantJson,
      content: [
        { type: "text", text: "short" },
        { type: "text", text: huge },
      ],
    }
    const [short, long] = encoded(value, 20_000).content
    expect(short).toEqual({ type: "text", text: "short" })
    expect(long).toMatchObject({
      textCut: true,
      detailRevision: SessionViewer.detail(decode(value), 1)!.detailRevision,
    })
  })
})
test("the open text part says so and takes its text from memory", () => {
  const message = assistant([
    { type: "text", text: "done" },
    { type: "reasoning", text: "", time: { created: 1 } },
    { type: "text", text: "" },
  ])
  const content = (text?: string) => {
    const view = SessionViewer.message(message, 1, { text })
    return view.type === "assistant" ? view.content : []
  }
  expect(content("so far")).toMatchObject([
    { text: "done" },
    { type: "reasoning", streaming: true },
    { text: "so far", streaming: true },
  ])
  expect(content("so far")[0]).not.toHaveProperty("streaming")
  // The other half of the character is still on its way.
  expect(content("a\ud83d")[2]).toMatchObject({ text: "a", streaming: true })
  expect(content()[2]).toMatchObject({ text: "", streaming: true })
  expect(SessionViewer.detail(message, 2, { text: "so far" })?.detail).toMatchObject({ text: "so far" })
  expect(SessionViewer.detail(message, 2, { text: "a\ud83d" })?.detail).toMatchObject({ text: "a" })

  // A finished last part keeps its stored text.
  const finished = SessionViewer.message(assistant([{ type: "text", text: "done" }]), 1, { text: "other" })
  expect(finished).toMatchObject({ content: [{ text: "done" }] })
})

test("a running call names what it started from its progress", () => {
  const part = { type: "tool", id: "call_1", name: "shell", time }
  const calls = new Map([["call_1", { shellID: "sh_live", output: "x" }]])
  const view = (state: object) => SessionViewer.message(assistant([{ ...part, state }]), 1, { calls })
  expect(view({ status: "running", input: { command: "ls" }, metadata: {} })).toMatchObject({
    content: [{ shellID: "sh_live" }],
  })
  expect(view(done({ command: "ls" }, { shellID: "sh_1" }))).toMatchObject({ content: [{ shellID: "sh_1" }] })
})

test("a running call has its progress in both its summary and its detail", () => {
  const state = { status: "running", input: { code: "1" }, metadata: { kept: 1 } }
  const message = assistant([{ type: "tool", id: "call_1", name: "execute", state, time }])
  const toolCalls = [{ tool: "read", status: "completed", input: { path: "/a" }, title: undefined }]
  const calls = new Map([["call_1", { toolCalls, extra: undefined }]])
  expect(SessionViewer.message(message, 1, { calls })).toMatchObject({ content: [{ detail: { total: 1 } }] })
  const detail = SessionViewer.detail(message, 0, { calls })!
  expect(Schema.encodeSync(SessionView.PartDetail)(detail).detail).toMatchObject({
    state: { metadata: { kept: 1, toolCalls: [{ tool: "read" }] } },
  })
  // It names what is stored, so it doesn't change with every step.
  expect(detail.detailRevision).toBe(SessionViewer.detail(message, 0)!.detailRevision)
  const circular: Record<string, unknown> = {}
  circular.self = circular
  expect(SessionViewer.detail(message, 0, { calls: new Map([["call_1", circular]]) })).toEqual(
    SessionViewer.detail(message, 0),
  )
})

it.effect("looks up a page's media in statements under 100 bound parameters", () =>
  Effect.gen(function* () {
    const { db } = yield* Database.Service
    const ids = Array.from({ length: 200 }, () => SessionMessage.ID.create())
    expect((yield* SessionBlob.ownRefs(db, SessionSchema.ID.create(), ids)).size).toBe(200)
  }).pipe(
    Effect.provide(
      AppNodeBuilder.build(Database.node, [
        Database.node.replace(
          Database.configuredClient(Layer.suspend(() => sqliteLayer({ storage: makeDurableObjectStorage() }))),
        ),
      ]),
    ),
  ),
)

test("a detail is found by its ordinal and named by its revision", () => {
  const message = assistant([
    { type: "text", text: "a" },
    { type: "reasoning", text: "b" },
  ])
  const view = SessionViewer.message(message, 1)
  if (view.type !== "assistant") throw new Error("not an assistant message")
  expect(SessionViewer.detail(message, 1)?.detailRevision).toBe(view.content[1]!.detailRevision!)
  expect(SessionViewer.detail(message, 0)?.detailRevision).toHaveLength(22)
  expect(SessionViewer.detail(message, 2)).toBeUndefined()
})
