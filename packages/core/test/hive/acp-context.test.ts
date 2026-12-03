import type { LanguageModelV3Prompt, LanguageModelV3StreamPart } from "@ai-sdk/provider"
import { afterEach, describe, expect, test } from "bun:test"
import path from "path"
import { HiveHarness } from "../../src/hive/harness"
import { HiveTouch } from "../../src/hive/touch"
import { AcpCarryover } from "../../src/plugin/provider/acp/carryover"
import { AcpLanguageModel } from "../../src/plugin/provider/acp/language-model"
import { AcpPermission } from "../../src/plugin/provider/acp/permission"
import { AcpSessions } from "../../src/plugin/provider/acp/sessions"
import { tmpdir } from "../fixture/tmpdir"

const agent = path.join(import.meta.dir, "fixture", "acp-agent.ts")
const bun = process.execPath

type Report = { blocks: string[]; prompts: number; loaded: boolean; meta?: { claudeCode?: { options?: Record<string, unknown> } } }

describe("ACP context and lockdown", () => {
  const registries: AcpSessions.Interface[] = []
  const temporary: Array<{ [Symbol.asyncDispose]: () => Promise<void> }> = []
  afterEach(async () => {
    registries.splice(0).forEach((registry) => registry.dispose())
    await Promise.all(temporary.splice(0).map((dir) => dir[Symbol.asyncDispose]()))
  })

  const setup = async (options: AcpSessions.Options = {}) => {
    const directory = await tmpdir()
    temporary.push(directory)
    const registry = AcpSessions.make(options)
    registries.push(registry)
    // Reports what the agent received and everything the harness streamed.
    const run = async (input: Partial<AcpSessions.Request> & { args?: string[] } = {}) => {
      const chunks: string[] = []
      await registry.run(
        {
          target: { id: "codex", command: bun, args: input.args ?? [agent] },
          sessionID: "ses_1",
          directory: directory.path,
          model: "fast",
          system: "SYS",
          text: "hello",
          decide: async () => ({ outcome: { outcome: "cancelled" } }),
          emit: (update) => {
            if (update.sessionUpdate === "agent_message_chunk" && update.content.type === "text") chunks.push(update.content.text)
          },
          ...input,
        },
        new AbortController().signal,
      )
      return { text: chunks.join(""), report: JSON.parse(chunks.join("").replace(/^REPLAYED HISTORY/, "")) as Report }
    }
    return { registry, run }
  }

  test("a held session outlives the idle timeout, a released one stops", async () => {
    const { registry, run } = await setup({ idleMs: 60 })
    await run()
    registry.hold("ses_1", true)
    await Bun.sleep(250)
    // Still the same ACP session: the harness kept what it had.
    expect((await run()).report).toMatchObject({ prompts: 2, blocks: ["hello"] })
    registry.hold("ses_1", false)
    await Bun.sleep(250)
    expect((await run()).report).toMatchObject({ prompts: 1, blocks: ["SYS", "hello"] })
  })

  test("a new ACP session for a session with history gets the carry-over once, as its own block", async () => {
    const { run } = await setup({ idleMs: 40 })
    await run()
    await Bun.sleep(200)
    const restarted = await run({ carryover: "HISTORY" })
    expect(restarted.report).toMatchObject({ blocks: ["SYS", "HISTORY", "hello"], prompts: 1, loaded: false })
    expect((await run({ carryover: "HISTORY" })).report.blocks).toEqual(["hello"])
  })

  test("a harness that can load the session restores it instead of being sent a carry-over", async () => {
    const { run } = await setup({ idleMs: 40 })
    const args = [agent, "--load"]
    await run({ args })
    await Bun.sleep(200)
    const restored = await run({ args, carryover: "HISTORY" })
    expect(restored.report).toMatchObject({ blocks: ["hello"], prompts: 1, loaded: true })
    // The history the harness replays while loading is not part of the reply.
    expect(restored.text.startsWith("REPLAYED")).toBe(false)
  })

  test("a crashed harness is replaced and told what it missed", async () => {
    const { run } = await setup()
    await expect(run({ text: "crash" })).rejects.toThrow("exited with code 3")
    expect((await run({ carryover: "HISTORY" })).report.blocks).toEqual(["SYS", "HISTORY", "hello"])
  })

  test("claude is started without the tools its agent denies, never with Task, and without user settings", async () => {
    const { run } = await setup()
    const target = { id: "claude", command: bun, args: [agent] }
    const permissions = [
      { action: "edit", resource: "*", effect: "deny" as const },
      { action: "shell", resource: "*", effect: "deny" as const },
      { action: "webfetch", resource: "*", effect: "deny" as const },
    ]
    const locked = (await run({ target, permissions })).report.meta?.claudeCode?.options
    expect(locked).toMatchObject({
      permissionMode: "default",
      settingSources: [],
      systemPrompt: { type: "preset", preset: "claude_code", append: "SYS" },
    })
    expect(locked?.disallowedTools).toEqual(["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash", "WebFetch", "WebSearch", "Task"])
    const { run: open } = await setup()
    const allowed = [
      { action: "edit", resource: "*", effect: "allow" as const },
      { action: "shell", resource: "*", effect: "deny" as const },
      { action: "shell", resource: "git *", effect: "allow" as const },
    ]
    expect((await open({ target, permissions: allowed })).report.meta?.claudeCode?.options?.disallowedTools).toEqual(["Task"])
    expect(AcpPermission.disallowedTools([])).toEqual(["Task"])
    expect(AcpPermission.disallowedTools([{ action: "read", resource: "*", effect: "deny" }])).toEqual([
      "Read",
      "Glob",
      "Grep",
      "LS",
      "NotebookRead",
      "Task",
    ])
  })

  test("switching back to a harness after running on another starts fresh with the carry-over", async () => {
    const { run } = await setup()
    await run()
    await run({ target: { id: "gemini", command: bun, args: [agent] } })
    // The first harness never saw the turns that ran on the second one, so it must not resume its old session.
    expect((await run({ carryover: "HISTORY" })).report.blocks).toEqual(["SYS", "HISTORY", "hello"])
  })
})

describe("ACP model request", () => {
  const registries: AcpSessions.Interface[] = []
  afterEach(() => registries.splice(0).forEach((registry) => registry.dispose()))

  const model = async () => {
    const directory = await tmpdir()
    const registry = AcpSessions.make()
    registries.push(registry)
    return {
      directory,
      model: new AcpLanguageModel.Model("acp-codex", "fast", {
        run: (call, signal) =>
          registry.run(
            {
              target: { id: "codex", command: bun, args: [agent] },
              sessionID: call.sessionID,
              directory: directory.path,
              model: call.modelID,
              system: call.system,
              text: call.text,
              carryover: call.carryover,
              decide: async () => ({ outcome: { outcome: "cancelled" } }),
              emit: call.emit,
            },
            signal,
          ),
      }),
    }
  }

  const collect = async (target: AcpLanguageModel.Model, prompt: LanguageModelV3Prompt) => {
    const { stream } = await target.doStream({
      prompt,
      headers: { [AcpLanguageModel.KIND_HEADER]: "primary", [AcpLanguageModel.SESSION_HEADER]: "ses_1" },
    })
    const parts: LanguageModelV3StreamPart[] = []
    await stream.pipeTo(new WritableStream({ write: (part) => void parts.push(part) }))
    return parts
  }

  const user = (text: string): LanguageModelV3Prompt[number] => ({ role: "user", content: [{ type: "text", text }] })
  const assistant = (text: string): LanguageModelV3Prompt[number] => ({ role: "assistant", content: [{ type: "text", text }] })

  test("a session moved here from another provider is sent its compaction summary, hidden, before the new message", async () => {
    const { model: target, directory } = await model()
    const parts = await collect(target, [
      { role: "system", content: "SYS" },
      user("<conversation-checkpoint>\n<summary>we built the parser</summary>\n</conversation-checkpoint>"),
      user("old question"),
      assistant("old answer"),
      user("continue"),
    ])
    await directory[Symbol.asyncDispose]()
    const report = JSON.parse(parts.flatMap((part) => (part.type === "text-delta" ? [part.delta] : [])).join("")) as Report
    expect(report.blocks).toHaveLength(3)
    expect(report.blocks[0]).toBe("SYS")
    expect(report.blocks[1]).toContain("we built the parser")
    expect(report.blocks[1]).toContain("User: old question")
    expect(report.blocks[1]).toContain("Assistant: old answer")
    expect(report.blocks[2]).toBe("continue")
  })

  test("the first turn of a session carries nothing over", async () => {
    const { model: target, directory } = await model()
    const parts = await collect(target, [{ role: "system", content: "SYS" }, user("hello")])
    await directory[Symbol.asyncDispose]()
    const report = JSON.parse(parts.flatMap((part) => (part.type === "text-delta" ? [part.delta] : [])).join("")) as Report
    expect(report.blocks).toEqual(["SYS", "hello"])
  })

  test("the carry-over keeps the newest history within its cap and prefers a checkpoint", () => {
    expect(AcpCarryover.build([user("only")])).toBeUndefined()
    const long = Array.from({ length: 40 }, (_, index) => [user(`q${index} ${"x".repeat(2_000)}`), assistant(`a${index}`)]).flat()
    const built = AcpCarryover.build([...long, user("now")])!
    expect(built.length).toBeLessThan(AcpCarryover.CAP_CHARS + 500)
    expect(built).toContain("a39")
    expect(built).not.toContain("q0 ")
    const withSummary = AcpCarryover.build([user("<conversation-checkpoint>S</conversation-checkpoint>"), user("older"), assistant("reply"), user("now")])!
    expect(withSummary).toContain("S</conversation-checkpoint>")
  })

  test("files a harness reads or edits are recorded for project memory; relative paths are not", async () => {
    const { model: target, directory } = await model()
    const seen: Array<[string, ReadonlyArray<string>]> = []
    const stop = HiveTouch.listen((sessionID, paths) => seen.push([sessionID, paths]))
    await collect(target, [{ role: "system", content: "SYS" }, user("think")])
    stop()
    await directory[Symbol.asyncDispose]()
    expect(seen).toEqual([["ses_1", ["/work/a.ts"]]])
  })
})

describe("HiveHarness markers and capabilities", () => {
  test("every harness provider is named with the ACP marker", () => {
    expect(HiveHarness.displayName("claude")).toBe("Claude Code ⇄")
    expect(HiveHarness.displayName("mine")).toBe("mine ⇄")
  })

  test("mcpHttp comes from the harness's initialize answer", async () => {
    await using dir = await tmpdir()
    const found = await HiveHarness.inspect({ id: "mine", name: "mine", command: bun, args: [agent] }, dir.path)
    expect(found).toMatchObject({ found: true, signedIn: true, mcpHttp: true })
  })

  test("commands are located through the repo's which", async () => {
    expect(await HiveHarness.locate(path.basename(bun))).toBeDefined()
    expect(await HiveHarness.locate("no-such-harness-command")).toBeUndefined()
  })
})
