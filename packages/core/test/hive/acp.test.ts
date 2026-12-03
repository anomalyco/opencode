import type { LanguageModelV3Prompt, LanguageModelV3StreamPart } from "@ai-sdk/provider"
import { afterEach, describe, expect, test } from "bun:test"
import { AbsolutePath } from "@opencode/core/schema"
import { Location } from "@opencode/core/location"
import { Global } from "@opencode/util/global"
import { Effect, Layer } from "effect"
import fs from "fs/promises"
import path from "path"
import { HiveHarness } from "../../src/hive/harness"
import { AcpConnection } from "../../src/plugin/provider/acp/connection"
import { AcpLanguageModel } from "../../src/plugin/provider/acp/language-model"
import { AcpMcp } from "../../src/plugin/provider/acp/mcp"
import { AcpPermission } from "../../src/plugin/provider/acp/permission"
import { AcpSessions } from "../../src/plugin/provider/acp/sessions"
import { it } from "../lib/effect"
import { location } from "../fixture/location"
import { tmpdir, tmpdirScoped } from "../fixture/tmpdir"

const agent = path.join(import.meta.dir, "fixture", "acp-agent.ts")
const bun = process.execPath
const missing = path.join(import.meta.dir, "fixture", "no-such-harness")

describe("HiveHarness", () => {
  test("built-ins carry their commands and settings override or add harnesses", () => {
    const builtin = HiveHarness.entries({})
    expect(builtin.map((entry) => [entry.id, entry.command, entry.args])).toEqual([
      ["claude", "claude-agent-acp", []],
      ["antigravity", "agy", ["acp"]],
      ["codex", "codex-acp", []],
      ["gemini", "gemini", ["--acp"]],
    ])
    const changed = HiveHarness.entries({
      harnesses: { codex: { command: "/opt/codex" }, mine: { command: "/opt/mine", args: ["serve"] }, "Not Valid": { command: "x" } },
    })
    expect(changed.find((entry) => entry.id === "codex")).toMatchObject({ command: "/opt/codex", args: [] })
    expect(changed.find((entry) => entry.id === "mine")).toMatchObject({ command: "/opt/mine", args: ["serve"] })
    expect(changed.some((entry) => entry.id === "Not Valid")).toBe(false)
  })

  it.live("detects found harnesses, lists their models and reports a signed-out one", () =>
    Effect.gen(function* () {
      const config = yield* tmpdirScoped()
      const directory = yield* tmpdirScoped()
      yield* Effect.promise(async () => {
        await fs.mkdir(path.join(config.path, "hive"), { recursive: true })
        await Bun.write(
          path.join(config.path, "hive", "settings.json"),
          JSON.stringify({
            harnesses: {
              claude: { command: bun, args: [agent] },
              antigravity: { command: missing },
              codex: { command: missing },
              gemini: { command: missing },
              locked: { command: bun, args: [agent, "--auth"] },
            },
          }),
        )
      })
      const layer = HiveHarness.layer.pipe(
        Layer.provide(Global.layerWith({ config: config.path })),
        Layer.provide(
          Layer.succeed(
            Location.Service,
            Location.Service.of(location(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))),
          ),
        ),
      )
      const list = yield* HiveHarness.Service.use((service) => service.list()).pipe(Effect.provide(layer))
      const byID = Object.fromEntries(list.map((harness) => [harness.id, harness]))
      expect(byID.claude).toMatchObject({
        providerID: "acp-claude",
        found: true,
        signedIn: true,
        models: [
          { id: "fast", name: "Fast" },
          { id: "smart", name: "Smart" },
        ],
      })
      expect(byID.codex).toMatchObject({ found: false, models: [] })
      expect(byID.gemini?.found).toBe(false)
      expect(byID.locked).toMatchObject({
        providerID: "acp-locked",
        found: true,
        signedIn: false,
        models: [],
        problem: `Not signed in: run \`${bun} --login\` once`,
      })
    }),
  )
})

describe("ACP provider", () => {
  const registries: AcpSessions.Interface[] = []
  const temporary: Array<{ [Symbol.asyncDispose]: () => Promise<void> }> = []
  afterEach(async () => {
    registries.splice(0).forEach((registry) => registry.dispose())
    await Promise.all(temporary.splice(0).map((dir) => dir[Symbol.asyncDispose]()))
  })

  const setup = async (input: { id?: string; args?: string[]; decide?: AcpSessions.Request["decide"]; bridge?: boolean } = {}) => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make()
    registries.push(registry)
    const target = { id: input.id ?? "codex", command: bun, args: input.args ?? [agent] }
    const model = new AcpLanguageModel.Model("acp-" + target.id, "fast", {
      run: (call, signal) =>
        registry.run(
          {
            target,
            sessionID: call.sessionID,
            directory: directory.path,
            model: call.modelID,
            system: call.system,
            text: call.text,
            bridge: input.bridge ? () => AcpMcp.serve("ses_1", async () => ({ text: "ok", failed: false })) : undefined,
            decide: input.decide ?? (async () => ({ outcome: { outcome: "cancelled" } })),
            emit: call.emit,
          },
          signal,
        ),
    })
    return { model, registry }
  }

  const prompt = (...users: string[]): LanguageModelV3Prompt => [
    { role: "system", content: "SYS" },
    ...users.flatMap((text, index): LanguageModelV3Prompt =>
      index === users.length - 1
        ? [{ role: "user", content: [{ type: "text", text }] }]
        : [
            { role: "user", content: [{ type: "text", text }] },
            { role: "assistant", content: [{ type: "text", text: "earlier answer" }] },
          ],
    ),
  ]

  const collect = async (
    model: AcpLanguageModel.Model,
    messages: LanguageModelV3Prompt,
    options: { signal?: AbortSignal; session?: string } = {},
  ) => {
    const { stream } = await model.doStream({
      prompt: messages,
      abortSignal: options.signal,
      headers: {
        [AcpLanguageModel.KIND_HEADER]: "primary",
        [AcpLanguageModel.SESSION_HEADER]: options.session ?? "ses_1",
      },
    })
    const parts: LanguageModelV3StreamPart[] = []
    await stream.pipeTo(new WritableStream({ write: (part) => void parts.push(part) }))
    return parts
  }

  const text = (parts: LanguageModelV3StreamPart[]) =>
    parts.flatMap((part) => (part.type === "text-delta" ? [part.delta] : [])).join("")

  const report = (parts: LanguageModelV3StreamPart[]) =>
    JSON.parse(text(parts)) as { blocks: string[]; model: string; prompts: number; meta?: unknown; mcp: number }

  test("streams the harness's reply as text parts", async () => {
    const { model } = await setup()
    const parts = await collect(model, prompt("hello"))
    expect(parts.map((part) => part.type)).toEqual([
      "stream-start",
      "text-start",
      "text-delta",
      "text-delta",
      "text-end",
      "finish",
    ])
    expect(report(parts)).toMatchObject({ blocks: ["SYS", "hello"], model: "fast", prompts: 1 })
    expect(parts.at(-1)).toMatchObject({ type: "finish", finishReason: { unified: "stop", raw: "end_turn" } })
  })

  test("sends the system prompt once and only the newest user message afterwards", async () => {
    const { model } = await setup()
    await collect(model, prompt("first"))
    const second = report(await collect(model, prompt("first", "second")))
    // One ACP session served both turns, and the harness already has the history and the system prompt.
    expect(second).toMatchObject({ blocks: ["second"], prompts: 2 })
  })

  test("gives claude its system prompt through session/new instead of the prompt", async () => {
    const { model } = await setup({ id: "claude" })
    const reply = report(await collect(model, prompt("hello")))
    expect(reply.blocks).toEqual(["hello"])
    expect(reply.meta).toMatchObject({
      claudeCode: { options: { systemPrompt: { type: "preset", preset: "claude_code", append: "SYS" } } },
    })
  })

  test("keeps a separate ACP session for each opencode session", async () => {
    const { model } = await setup()
    await collect(model, prompt("one"), { session: "ses_a" })
    expect(report(await collect(model, prompt("two"), { session: "ses_b" }))).toMatchObject({
      blocks: ["SYS", "two"],
      prompts: 1,
    })
  })

  test("selects the requested model when it differs from the session's", async () => {
    const { model, registry } = await setup()
    await collect(model, prompt("hello"))
    const smart = new AcpLanguageModel.Model("acp-codex", "smart", model.dependencies)
    expect(report(await collect(smart, prompt("again"))).model).toBe("smart")
    registry.dispose()
  })

  test("shows thoughts as reasoning and tool calls as reasoning lines without tool-call parts", async () => {
    const { model } = await setup()
    const parts = await collect(model, prompt("think"))
    const reasoning = parts.flatMap((part) => (part.type === "reasoning-delta" ? [part.delta] : [])).join("")
    expect(reasoning).toBe("pondering ⇄ Read file (pending)\n⇄ Read file (completed)\n")
    expect(parts.some((part) => part.type === "tool-call")).toBe(false)
    expect(text(parts)).toBe("done")
    expect(parts.at(-1)).toMatchObject({
      type: "finish",
      usage: { inputTokens: { total: 10 }, outputTokens: { total: 5, reasoning: 2, text: 3 } },
    })
  })

  describe("permissions", () => {
    const run = async (kind: string, allowed: boolean) => {
      const asked: AcpPermission.Mapped[] = []
      const { model } = await setup({
        decide: (request) =>
          AcpPermission.decide(request, async (mapped) => {
            asked.push(mapped)
            return allowed
          }),
      })
      return { asked, reply: text(await collect(model, prompt(`perm:${kind}`))) }
    }

    test("allow picks the one-time allow option, never the always option", async () => {
      const { asked, reply } = await run("edit", true)
      expect(reply).toBe("outcome=yes")
      expect(asked).toEqual([
        { action: "edit", resources: ["/work/file.txt"], metadata: { acp: true, kind: "edit", title: "Tool edit" } },
      ])
    })

    test("deny picks the one-time reject option", async () => {
      expect((await run("edit", false)).reply).toBe("outcome=no")
    })

    test("maps execute to shell with the command, read to read and fetch to webfetch", async () => {
      expect((await run("execute:ls -la", true)).asked[0]).toMatchObject({ action: "shell", resources: ["ls -la"] })
      expect((await run("read", true)).asked[0]).toMatchObject({ action: "read", resources: ["/work/file.txt"] })
      expect((await run("fetch:https://x.dev", true)).asked[0]).toMatchObject({ action: "webfetch", resources: ["Tool fetch"] })
    })

    test("a failing check is a rejection", async () => {
      const response = await AcpPermission.decide(
        {
          sessionId: "s",
          toolCall: { toolCallId: "1", kind: "edit" },
          options: [{ optionId: "no", name: "No", kind: "reject_once" }],
        },
        () => Promise.reject(new Error("blocked")),
      )
      expect(response).toEqual({ outcome: { outcome: "selected", optionId: "no" } })
    })
  })

  test("a signed-out harness fails the request with the login hint", async () => {
    const { model } = await setup({ args: [agent, "--auth"] })
    const parts = await collect(model, prompt("hello"))
    const error = parts.find((part) => part.type === "error")
    expect(error?.error).toBeInstanceOf(AcpConnection.AuthRequired)
    expect((error?.error as Error).message).toBe(`Not signed in: run \`${bun} --login\` once`)
  })

  test("a harness that exits mid-turn produces an error part", async () => {
    const { model } = await setup()
    const parts = await collect(model, prompt("crash"))
    const error = parts.find((part) => part.type === "error")
    expect((error?.error as Error).message).toContain("exited with code 3")
  })

  test("an aborted request sends session/cancel and finishes as cancelled", async () => {
    const { model } = await setup()
    const abort = new AbortController()
    const { stream } = await model.doStream({
      prompt: prompt("hang"),
      abortSignal: abort.signal,
      headers: { [AcpLanguageModel.KIND_HEADER]: "primary", [AcpLanguageModel.SESSION_HEADER]: "ses_1" },
    })
    const parts: LanguageModelV3StreamPart[] = []
    // The fake agent only answers once cancelled, and says "waiting" first, so aborting then is the only way out.
    await stream.pipeTo(
      new WritableStream({
        write: (part) => {
          parts.push(part)
          if (part.type === "text-delta" && part.delta === "waiting") abort.abort()
        },
      }),
    )
    expect(parts.at(-1)).toMatchObject({ type: "finish", finishReason: { raw: "cancelled" } })
  })

  const direct = (registry: AcpSessions.Interface, directory: string, input: Partial<AcpSessions.Request>, signal = new AbortController().signal) =>
    registry.run(
      {
        target: { id: "codex", command: bun, args: [agent] },
        sessionID: "ses_1",
        directory,
        model: "fast",
        system: "SYS",
        text: "hello",
        decide: async () => ({ outcome: { outcome: "cancelled" } }),
        emit: () => undefined,
        ...input,
      },
      signal,
    )

  test("a harness that ignores session/cancel is killed after the grace period", async () => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make({ cancelGraceMs: 100 })
    registries.push(registry)
    const abort = new AbortController()
    const updates: string[] = []
    const turn = direct(
      registry,
      directory.path,
      {
        text: "ignore",
        emit: (update) => {
          if (update.sessionUpdate === "agent_message_chunk") abort.abort()
          updates.push(update.sessionUpdate)
        },
      },
      abort.signal,
    )
    await expect(turn).rejects.toBeInstanceOf(AcpSessions.Cancelled)
    // The wedged process is gone, so the next turn gets a fresh ACP session.
    const next = await direct(registry, directory.path, { text: "hello" })
    expect(next.stopReason).toBe("end_turn")
  })

  test("an already aborted turn never starts a process", async () => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make()
    registries.push(registry)
    const abort = new AbortController()
    abort.abort()
    const result = await direct(registry, directory.path, { target: { id: "codex", command: missing, args: [] } }, abort.signal)
    expect(result.stopReason).toBe("cancelled")
  })

  const reports = (registry: AcpSessions.Interface, directory: string, input: Partial<AcpSessions.Request>) => {
    const parts: string[] = []
    return direct(registry, directory, {
      ...input,
      emit: (update) => {
        if (update.sessionUpdate === "agent_message_chunk" && update.content.type === "text") parts.push(update.content.text)
      },
    }).then(() => JSON.parse(parts.join("")) as { blocks: string[]; prompts: number; meta?: unknown })
  }

  test("a changed system prompt is delivered again", async () => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make()
    registries.push(registry)
    await reports(registry, directory.path, {})
    expect((await reports(registry, directory.path, {})).blocks).toEqual(["hello"])
    expect(await reports(registry, directory.path, { system: "OTHER" })).toMatchObject({
      blocks: ["OTHER", "hello"],
      prompts: 3,
    })
  })

  test("a changed system prompt restarts a claude session with the new append", async () => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make()
    registries.push(registry)
    const target = { id: "claude", command: bun, args: [agent] }
    await reports(registry, directory.path, { target })
    const second = await reports(registry, directory.path, { target, system: "OTHER" })
    expect(second.prompts).toBe(1)
    expect(second.blocks).toEqual(["hello"])
    expect(second.meta).toMatchObject({
      claudeCode: { options: { systemPrompt: { type: "preset", preset: "claude_code", append: "OTHER" } } },
    })
    // The restarted session is the live one.
    expect((await reports(registry, directory.path, { target, system: "OTHER" })).prompts).toBe(2)
  })

  test("an orchestrator's session gets the subagent-only MCP server", async () => {
    const orchestrator = await setup({ bridge: true })
    expect(report(await collect(orchestrator.model, prompt("hello"))).mcp).toBe(1)
    const worker = await setup()
    expect(report(await collect(worker.model, prompt("hello"))).mcp).toBe(0)
  })
})

describe("subagent MCP bridge", () => {
  test("lists only the subagent tool and runs it for its session behind the bearer token", async () => {
    const calls: Array<{ sessionID: string; input: unknown }> = []
    const bridge = AcpMcp.serve("ses_orch", async (sessionID, input) => {
      calls.push({ sessionID, input })
      return { text: "started", failed: false }
    })
    if (!("url" in bridge.server)) throw new Error("expected an http server")
    const url = bridge.server.url
    const headers = Object.fromEntries(bridge.server.headers.map((header) => [header.name, header.value]))
    const rpc = (method: string, params?: unknown, auth = true) =>
      fetch(url, {
        method: "POST",
        headers: { "content-type": "application/json", ...(auth ? headers : {}) },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      })
    try {
      expect((await rpc("tools/list", undefined, false)).status).toBe(401)
      const listed = (await (await rpc("tools/list")).json()) as { result: { tools: Array<{ name: string }> } }
      expect(listed.result.tools.map((tool) => tool.name)).toEqual(["subagent"])
      const called = (await (
        await rpc("tools/call", { name: "subagent", arguments: { agent: "hive/s/a", description: "d", prompt: "p" } })
      ).json()) as { result: { content: Array<{ type: string; text: string }>; isError: boolean } }
      expect(called.result).toEqual({ content: [{ type: "text", text: "started" }], isError: false })
      expect(calls).toEqual([{ sessionID: "ses_orch", input: { agent: "hive/s/a", description: "d", prompt: "p" } }])
      const other = (await (await rpc("tools/call", { name: "bash", arguments: {} })).json()) as { error: { code: number } }
      expect(other.error.code).toBe(-32602)
    } finally {
      bridge.close()
    }
  })
})
