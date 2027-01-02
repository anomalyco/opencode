import { describe, expect } from "bun:test"
import path from "node:path"
import { Effect } from "effect"
import { SessionRecord } from "@opencode/core/plugin/provider/claude-agent/sync/record"
import { RequestKind } from "@opencode/core/plugin/provider/claude-agent/language-model/request-kind"
import { it } from "../../../../lib/effect"
import { FakeClaude } from "../lib/fake-claude"
import { TestSessions } from "../lib/sessions"
import { TestTools } from "../lib/tools"

const first = TestSessions.prompt("Remember the marker COPPER-OTTER. Reply only with that marker.")

describe("Claude history branches", () => {
  it.effect("a failed compaction deletes its temporary branch and keeps the unmodified primary history resumable", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn({ recording: "api-error" }),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectTurn({ index: 1 }),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      yield* TestSessions.reply(test.model, first)
      const before = yield* SessionRecord.make(test.storage).get("session-a")
      const reply = yield* TestSessions.reply(test.model, TestSessions.followup("Summarize"), "session-a", "compaction")
      const error = reply.find((part) => part.type === "error")
      expect(String(error?.error)).toContain("claude-does-not-exist")
      expect(claude.removed).toEqual([claude.forks[0]!.sessionID])
      expect(yield* SessionRecord.make(test.storage).get("session-a")).toEqual(before)
      expect(TestSessions.text(yield* TestSessions.reply(test.model, TestSessions.followup())).trim()).toBe(
        "COPPER-OTTER",
      )
      expect(claude.runs).toHaveLength(2)
      yield* test.registry.close()
      claude.check()
    }),
  )

  it.effect("a branch is forked and deleted in the chat's own Claude config folder", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn({ recording: "api-error" }),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      const folder = path.resolve("/claude-work")
      const work = yield* TestSessions.model(test.sessions, { configDir: folder })
      yield* TestSessions.reply(work, first)
      yield* TestSessions.reply(work, TestSessions.followup("Summarize"), "session-a", "compaction")
      expect(claude.forks).toHaveLength(1)
      expect(claude.forks[0]!.configDir).toBe(folder)
      // The fake reports a removal from a different folder as an error in check().
      expect(claude.removed).toEqual([claude.forks[0]!.sessionID])
      yield* test.registry.close()
      claude.check()
    }),
  )

  it.effect("a fork finds its source after reload and rebuilds safely if that transcript has disappeared", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectTurn({ index: 1 }),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectInterrupt(),
      ])
      const saved = TestSessions.storage()
      const old = yield* TestSessions.start(claude, saved)
      yield* TestSessions.reply(old.model, first)
      yield* TestSessions.reply(old.model, TestSessions.followup())
      const source = (yield* SessionRecord.make(saved).get("session-a"))!
      yield* old.registry.close()
      const next = yield* TestSessions.start(claude, saved)
      const fork = (sessionID: string) =>
        Effect.promise(async () => {
          const result = await next.model.doStream({
            prompt: TestSessions.followup("A forked question"),
            headers: {
              [RequestKind.HEADER]: "primary",
              [RequestKind.SESSION_HEADER]: sessionID,
              [RequestKind.FORK_HEADER]: "session-a",
            },
          })
          return TestSessions.collect(result.stream)
        })
      yield* fork("child-a")
      expect(claude.forks[0]!.source).toBe(source.claudeSessionID)
      expect(claude.runs[1]!.args).toContain(`--resume=${claude.forks[0]!.sessionID}`)
      claude.transcripts.delete(source.claudeSessionID)
      yield* fork("child-b")
      expect(claude.forks).toHaveLength(1)
      expect(claude.runs[2]!.args.some((arg) => arg.startsWith("--resume="))).toBe(false)
      const rebuilt = JSON.stringify(
        claude.runs[2]!.received.find((message) => message.type === "user").message.content,
      )
      expect(rebuilt).toContain("COPPER-OTTER")
      expect(rebuilt).toContain("A forked question")
      yield* next.registry.close()
      claude.check()
    }),
  )

  it.effect("undo resends an unchanged question, then branches again using remapped checkpoints", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectTurn({ index: 1 }),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      const records = SessionRecord.make(test.storage)
      yield* TestSessions.reply(test.model, first)
      yield* TestSessions.reply(test.model, TestSessions.followup())
      const original = (yield* records.get("session-a"))!
      yield* TestSessions.reply(test.model, TestSessions.followup())
      const branch = (yield* records.get("session-a"))!
      expect(claude.forks[0]!.boundary).toBe(original.history![1]!.claudeMessageID!)
      expect(claude.runs[1]!.received.find((message) => message.type === "user").message.content).toEqual([
        { type: "text", text: "What was the marker? Reply only with it." },
      ])
      expect(branch.claudeSessionID).not.toBe(original.claudeSessionID)
      expect(branch.history![1]!.claudeMessageID).not.toBe(original.history![1]!.claudeMessageID)
      const reply = yield* TestSessions.reply(test.model, TestSessions.followup("Another replacement"))
      expect(claude.forks).toHaveLength(2)
      expect(claude.forks[1]).toMatchObject({
        source: branch.claudeSessionID,
        boundary: branch.history![1]!.claudeMessageID,
      })
      expect(claude.runs[2]!.received.find((message) => message.type === "user").message.content).toEqual([
        { type: "text", text: "Another replacement" },
      ])
      expect(reply.find((part) => part.type === "text-end")?.providerMetadata?.["claude-agent"]?.sessionID).toBe(
        claude.forks[1]!.sessionID,
      )
      expect(claude.removed).toHaveLength(0)
      yield* test.registry.close()
      claude.check()
    }),
  )

  it.effect("an edited earlier reply forks before it and sends the edited history", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      yield* TestSessions.reply(test.model, first)
      const prompt = TestSessions.followup()
      prompt[2] = { role: "assistant", content: [{ type: "text", text: "REVISED-MARKER" }] }
      yield* TestSessions.reply(test.model, prompt)
      expect(claude.forks).toHaveLength(1)
      expect(claude.runs[1]!.args).toContain(`--resume=${claude.forks[0]!.sessionID}`)
      const user = JSON.stringify(claude.runs[1]!.received.find((message) => message.type === "user").message.content)
      expect(user).toContain("REVISED-MARKER")
      expect(user).not.toContain("COPPER-OTTER")
      yield* test.registry.close()
      claude.check()
    }),
  )

  it.effect("a saved checkpoint on a prompt absorbed mid-turn branches from the checkpoint before it", () =>
    Effect.gen(function* () {
      const claude = FakeClaude.make([
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectTurn({ index: 1 }),
        FakeClaude.expectInterrupt(),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      const records = SessionRecord.make(test.storage)
      yield* TestSessions.reply(test.model, first)
      yield* TestSessions.reply(test.model, TestSessions.followup("Absorbed question"))
      const original = (yield* records.get("session-a"))!
      const transcript = claude.transcripts.get(original.claudeSessionID)!
      const absorbed = transcript.find((message) => message.uuid === original.history![2]!.claudeMessageID)!
      Object.assign(absorbed, { isQueuedCommand: true })
      yield* TestSessions.reply(test.model, [
        ...TestSessions.followup("Absorbed question"),
        { role: "assistant", content: [{ type: "text", text: "REVISED-MARKER" }] },
        { role: "user", content: [{ type: "text", text: "Next question" }] },
      ])
      expect(claude.forks).toHaveLength(1)
      expect(claude.forks[0]!.boundary).toBe(absorbed.uuid)
      const copied = claude.transcripts.get(claude.forks[0]!.sessionID)!
      const kept = transcript.findIndex((message) => message.uuid === original.history![1]!.claudeMessageID)
      expect(claude.runs[1]!.args).toContain(`--resume=${claude.forks[0]!.sessionID}`)
      expect(claude.runs[1]!.args).toContain(`--resume-session-at=${copied[kept]!.uuid}`)
      const input = JSON.stringify(claude.runs[1]!.received.find((message) => message.type === "user").message.content)
      expect(input).toContain("Absorbed question")
      expect(input).toContain("Next question")
      expect(input).not.toContain("COPPER-OTTER")
      expect(JSON.stringify(yield* records.get("session-a"))).not.toContain(absorbed.uuid)
      yield* test.registry.close()
      claude.check()
    }),
  )

  it.effect(
    "cancelling one generate branch leaves another and the primary session usable, and deletes both temporary branches",
    () =>
      Effect.gen(function* () {
        const claude = FakeClaude.make([
          FakeClaude.expectStartup(),
          FakeClaude.expectTurn(),
          FakeClaude.expectStartup(),
          FakeClaude.expectTurn({ recording: "text-cancel" }),
          FakeClaude.expectStartup(),
          FakeClaude.expectTurn({ recording: "utility" }),
          FakeClaude.expectInterrupt(),
          FakeClaude.expectInterrupt({ recording: "text-cancel" }),
          FakeClaude.expectInterrupt(),
          FakeClaude.expectTurn({ index: 1 }),
          FakeClaude.expectInterrupt(),
        ])
        const test = yield* TestSessions.start(claude)
        yield* TestSessions.reply(test.model, first)
        const before = yield* SessionRecord.make(test.storage).get("session-a")
        const stream = yield* TestSessions.stream(
          test.model,
          TestSessions.followup("Write a long answer"),
          "session-a",
          "generate",
        )
        const reader = stream.stream.getReader()
        yield* Effect.addFinalizer(() => Effect.promise(() => reader.cancel().catch(() => {})))
        yield* Effect.promise(async () => {
          for (;;) {
            const part = await reader.read()
            if (part.done) throw new Error("Generate ended before cancellation")
            if (part.value.type === "text-delta") break
          }
        })
        const other = yield* TestSessions.reply(
          test.model,
          TestSessions.followup("Reply only LILAC-HERON"),
          "session-a",
          "generate",
        )
        expect(TestSessions.text(other).trim()).toBe("LILAC-HERON")
        expect(claude.forks).toHaveLength(2)
        yield* Effect.promise(() => reader.cancel())
        expect(new Set(claude.removed)).toEqual(new Set(claude.forks.map((fork) => fork.sessionID)))
        expect(yield* SessionRecord.make(test.storage).get("session-a")).toEqual(before)
        expect(claude.runs[0]!.received.some((message) => message.request?.subtype === "interrupt")).toBe(false)
        expect(TestSessions.text(yield* TestSessions.reply(test.model, TestSessions.followup())).trim()).toBe(
          "COPPER-OTTER",
        )
        yield* test.registry.close()
        claude.check()
      }),
  )

  it.effect("compaction leaves a parked tool turn running and the next primary request starts from the summary", () =>
    Effect.gen(function* () {
      const tools = FakeClaude.replay("tools")
      // The first tool result is the first input after the step that parks.
      const parked = tools.findIndex(
        (step) => step.type === "exchange" && step.input.response?.response?.mcp_response !== undefined,
      )
      const claude = FakeClaude.make([
        ...tools.slice(0, parked),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn({ recording: "utility" }),
        FakeClaude.expectInterrupt(),
        ...tools.slice(parked),
        FakeClaude.expectStartup(),
        FakeClaude.expectTurn(),
        FakeClaude.expectInterrupt(),
      ])
      const test = yield* TestSessions.start(claude)
      const prompt = TestTools.prompt()
      TestTools.append(prompt, yield* TestTools.step(test.model, prompt), TestTools.output)
      yield* TestSessions.reply(test.model, [...prompt], "session-a", "compaction")
      expect(claude.forks).toHaveLength(1)
      expect(claude.removed).toEqual([claude.forks[0]!.sessionID])
      TestTools.append(prompt, yield* TestTools.step(test.model, prompt), TestTools.output)
      expect(TestSessions.text(yield* TestTools.step(test.model, prompt))).toBe("COPPER-OTTER")
      expect(claude.runs).toHaveLength(2)
      expect(claude.runs[0]!.received.some((message) => message.request?.subtype === "interrupt")).toBe(false)
      const compacted = TestSessions.prompt(
        "<conversation-checkpoint>Only SUMMARY-HERON remains.</conversation-checkpoint>",
      )
      yield* TestSessions.reply(test.model, compacted)
      expect(claude.runs[2]!.args.some((arg) => arg.startsWith("--resume="))).toBe(false)
      const input = JSON.stringify(claude.runs[2]!.received.find((message) => message.type === "user").message.content)
      expect(input).toContain("SUMMARY-HERON")
      expect(input).not.toContain("lookup")
      yield* test.registry.close()
      claude.check()
    }),
  )
})
