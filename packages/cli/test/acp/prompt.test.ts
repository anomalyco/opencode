import { describe, expect, test } from "bun:test"
import type { SessionNotification } from "@agentclientprotocol/sdk"
import type { OpenCodeEventEncoded } from "@opencode/protocol/groups/event"
import { Schema } from "effect"
import { mkdir } from "node:fs/promises"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { createTwoFilesPatch } from "diff"
import { tmpdir } from "../fixture/tmpdir"
import {
  delivered,
  fileDiff,
  durableEvent,
  ephemeralEvent,
  failed,
  interrupted,
  makeSession,
  reasoningDelta,
  reviewCommand,
  rpcError,
  startSession,
  startWire,
  stepEnded,
  succeeded,
  textDelta,
  tokens,
  toolCalled,
  toolFailed,
  toolProgress,
  toolStarted,
  toolSucceeded,
  turn,
  type Wire,
  type WireOptions,
} from "./wire-fixture"

const lost = { type: "provider.transport", message: "stream connection lost" }

// A "hold" prompt is admitted, streams, and fails a step, then waits on its retry until interrupted.
const held = {
  onPrompt: ({ sessionID, id, text }) =>
    text === "hold"
      ? [
          delivered(sessionID, id),
          textDelta(sessionID, "msg_held", "working"),
          durableEvent("session.step.failed", { sessionID, assistantMessageID: "msg_held", error: lost }),
          durableEvent("session.retry.scheduled", {
            sessionID,
            assistantMessageID: "msg_held",
            attempt: 1,
            at: 0,
            error: lost,
          }),
        ]
      : turn(sessionID, id),
  onInterrupt: ({ sessionID }) => [interrupted(sessionID)],
} satisfies WireOptions

describe("acp prompt turns over the wire", () => {
  test("streams an admitted turn and resolves with usage after its terminal event", async () => {
    const releaseAdmission = Promise.withResolvers<void>()
    await using acp = await startSession({ onPrompt: () => releaseAdmission.promise })
    await acp.request("session/set_config_option", {
      sessionId: acp.sessionId,
      configId: "model",
      value: "test/second-model",
    })
    acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 3.5 }))

    const prompt = acp.prompt(acp.sessionId, "hi")
    const settled = { value: false }
    void prompt.finally(() => {
      settled.value = true
    })
    const submitted = await acp.until(() => acp.server.prompts[0], "prompt submission")
    const sessionID = acp.sessionId
    acp.server.send(
      ...turn(
        sessionID,
        submitted.id,
        reasoningDelta(sessionID, "msg_assistant", "think-1"),
        reasoningDelta(sessionID, "msg_assistant", " continued"),
        textDelta(sessionID, "msg_assistant", "hello"),
        reasoningDelta(sessionID, "msg_assistant", "think-2", 1),
        toolStarted(sessionID, "call_ok", "shell"),
        toolCalled(sessionID, "call_ok", { command: "printf done", workdir: "sub" }),
        toolProgress(sessionID, "call_ok", { phase: 1 }),
        toolSucceeded(sessionID, "call_ok", { exit: 0 }, "done"),
        toolStarted(sessionID, "call_fail", "read"),
        toolCalled(sessionID, "call_fail", { path: "/workspace/missing.ts" }),
        toolFailed(sessionID, "call_fail", { error: { type: "tool.error", message: "not found" } }),
        stepEnded(sessionID, "msg_assistant", {
          tokens: { input: 100, output: 40, reasoning: 7, cache: { read: 11, write: 13 } },
        }),
      ),
    )
    await acp.until(() => turnUpdates(acp.updates).length === 11, "streamed updates")
    expect(settled.value).toBe(false)
    releaseAdmission.resolve()

    expect(await prompt).toEqual({
      stopReason: "end_turn",
      usage: {
        inputTokens: 100,
        outputTokens: 40,
        thoughtTokens: 7,
        cachedReadTokens: 11,
        cachedWriteTokens: 13,
        totalTokens: 171,
      },
      _meta: {},
    })
    expect(acp.server.submissions).toEqual([
      { kind: "prompt", sessionID, id: expect.stringMatching(/^msg_/), text: "hi", files: [], delivery: "steer" },
    ])
    expect(
      turnUpdates(acp.updates).map((item) => [
        item.update.sessionUpdate,
        "toolCallId" in item.update
          ? item.update.toolCallId
          : "messageId" in item.update
            ? item.update.messageId
            : undefined,
        "status" in item.update ? item.update.status : undefined,
      ]),
    ).toEqual([
      ["agent_thought_chunk", "msg_assistant:reasoning:0", undefined],
      ["agent_thought_chunk", "msg_assistant:reasoning:0", undefined],
      ["agent_message_chunk", "msg_assistant", undefined],
      ["agent_thought_chunk", "msg_assistant:reasoning:1", undefined],
      ["tool_call", "call_ok", "pending"],
      ["tool_call_update", "call_ok", "in_progress"],
      ["tool_call_update", "call_ok", "in_progress"],
      ["tool_call_update", "call_ok", "completed"],
      ["tool_call", "call_fail", "pending"],
      ["tool_call_update", "call_fail", "in_progress"],
      ["tool_call_update", "call_fail", "failed"],
    ])
    expect(turnUpdates(acp.updates)[2]?.update).toEqual({
      sessionUpdate: "agent_message_chunk",
      messageId: "msg_assistant",
      content: { type: "text", text: "hello" },
    })
    expect(turnUpdates(acp.updates)[5]?.update).toMatchObject({
      title: "printf done",
      kind: "execute",
      locations: [{ path: path.resolve("/workspace", "sub") }],
      rawInput: { command: "printf done", workdir: "sub" },
    })
    expect(turnUpdates(acp.updates)[7]?.update).toMatchObject({
      content: [{ type: "content", content: { type: "text", text: "done" } }],
      rawOutput: { metadata: { exit: 0 } },
    })
    expect(turnUpdates(acp.updates)[10]?.update).toMatchObject({
      content: [{ type: "content", content: { type: "text", text: "not found" } }],
      rawOutput: { error: "not found" },
    })
    expect(await acp.waitForUpdate((item) => item.update.sessionUpdate === "usage_update")).toEqual({
      sessionId: sessionID,
      update: { sessionUpdate: "usage_update", used: 171, size: 200_000, cost: { amount: 3.5, currency: "USD" } },
    })
  })

  test("reports full-file diffs for a completed edit and patch", async () => {
    await using dir = await tmpdir()
    const file = (name: string) => path.resolve(dir.path, name)
    const edited = "one\r\nthree\r\n"
    const indented = "  const x = 1\n  const y = 3\n"
    const formatted = "keep\nnew\n// formatted\n"
    const added = "two\n"
    await Promise.all([
      Bun.write(file("edited.ts"), edited),
      Bun.write(file("indented.ts"), indented),
      Bun.write(file("formatted.ts"), formatted),
      Bun.write(file("added.ts"), added),
    ])
    const patch = [
      "*** Begin Patch",
      "*** Update File: indented.ts",
      "@@",
      "   const x = 1",
      "-  const y = 2",
      "+  const y = 3",
      "*** Update File: formatted.ts",
      "@@",
      " keep",
      "-old",
      "+new",
      "*** Add File: added.ts",
      "+two",
      "*** Delete File: gone.ts",
      "*** End Patch",
    ].join("\n")
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_edit", "edit"),
          toolCalled(sessionID, "call_edit", { path: "edited.ts", oldString: "two", newString: "three" }),
          toolSucceeded(sessionID, "call_edit", { files: [fileDiff("edited.ts", "one\r\ntwo\r\n", edited)] }, "edited"),
          toolStarted(sessionID, "call_patch", "patch"),
          toolCalled(sessionID, "call_patch", { patchText: patch }),
          toolSucceeded(
            sessionID,
            "call_patch",
            {
              files: [
                trimmed("indented.ts", "  const x = 1\n  const y = 2\n", indented),
                fileDiff("formatted.ts", "keep\nold\n", formatted),
                fileDiff("added.ts", "", added, "added"),
                fileDiff("gone.ts", "gone\n", "", "deleted"),
                fileDiff("missing.ts", "one\n", "two\n"),
              ],
            },
            "patched",
          ),
          toolStarted(sessionID, "call_snippet", "edit"),
          toolCalled(sessionID, "call_snippet", { path: "edited.ts", oldString: "two", newString: "three" }),
          toolSucceeded(sessionID, "call_snippet", {}, "edited"),
        ),
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    await acp.prompt(session.sessionId, "edit the files")

    const completed = (id: string) =>
      turnUpdates(acp.updates).find(
        (item) =>
          item.update.sessionUpdate === "tool_call_update" &&
          item.update.toolCallId === id &&
          item.update.status === "completed",
      )?.update
    expect(completed("call_edit")).toMatchObject({
      content: [
        { type: "content", content: { type: "text", text: "edited" } },
        { type: "diff", path: file("edited.ts"), oldText: "one\r\ntwo\r\n", newText: edited },
      ],
    })
    expect(completed("call_patch")).toMatchObject({
      content: [
        { type: "content", content: { type: "text", text: "patched" } },
        { type: "diff", path: file("indented.ts"), oldText: "  const x = 1\n  const y = 2\n", newText: indented },
        { type: "diff", path: file("formatted.ts"), oldText: "keep\nold\n", newText: formatted },
        { type: "diff", path: file("added.ts"), oldText: null, newText: added },
        { type: "diff", path: file("gone.ts"), oldText: "gone\n", newText: "" },
      ],
    })
    expect(completed("call_snippet")).toMatchObject({
      content: [{ type: "content", content: { type: "text", text: "edited" } }],
    })
  })

  test("routes slash commands and compact through their session endpoints", async () => {
    await using acp = await startWire()
    acp.server.catalog.commands = [reviewCommand, { name: "compact", description: "Server compact" }]
    await acp.initialize()
    const session = await acp.newSession()

    const command = await acp.prompt(session.sessionId, "/review now")
    const compact = await acp.prompt(session.sessionId, "/compact")

    expect([command.stopReason, compact.stopReason]).toEqual(["end_turn", "end_turn"])
    expect(acp.server.submissions).toEqual([
      { kind: "command", sessionID: session.sessionId, name: "review", text: "now", files: [], delivery: "steer" },
      { kind: "compact", sessionID: session.sessionId, id: expect.stringMatching(/^msg_/) },
    ])
    expect(
      (await acp.waitForUpdate((item) => item.update.sessionUpdate === "available_commands_update")).update,
    ).toEqual({
      sessionUpdate: "available_commands_update",
      availableCommands: [
        { name: "review", description: "Review changes" },
        { name: "compact", description: "Compact the session" },
      ],
    })
  })

  test("keeps a slash command's multiline arguments verbatim (#69010)", async () => {
    await using acp = await startWire()
    acp.server.catalog.commands = [reviewCommand]
    await acp.initialize()
    const session = await acp.newSession()

    await acp.prompt(session.sessionId, '/review def greet():\n    return "hello  world"')
    await acp.prompt(session.sessionId, "/review\n  indented first line")

    expect(acp.server.submissions).toEqual([
      expect.objectContaining({ kind: "command", name: "review", text: 'def greet():\n    return "hello  world"' }),
      expect.objectContaining({ kind: "command", name: "review", text: "  indented first line" }),
    ])
  })

  test("reports a slash command's own failure message (#65715)", async () => {
    await using acp = await startSession({
      fetch: (request) =>
        /^\/api\/session\/[^/]+\/command$/.test(request.path)
          ? Response.json(
              { _tag: "CommandExecutionError", command: "review", message: "Usage: /review <target>" },
              { status: 500 },
            )
          : undefined,
    })

    expect(await rpcError(acp.prompt(acp.sessionId, "/review"))).toEqual({
      code: -32603,
      message: "Internal error: Usage: /review <target>",
      data: { service: "command", errorName: "CommandExecutionError" },
    })
  })

  test("offers skills as slash commands and attaches the skill a prompt names (#60434)", async () => {
    await using acp = await startWire()
    acp.server.catalog.skills = [
      { id: "aws", name: "aws", description: "AWS observability", path: "/skills/aws/SKILL.md", content: "" },
      { id: "review", name: "review", path: "/skills/review/SKILL.md", content: "" },
    ]
    await acp.initialize()
    const session = await acp.newSession()

    await acp.prompt(session.sessionId, "/aws check the logs")

    expect(
      (await acp.waitForUpdate((item) => item.update.sessionUpdate === "available_commands_update")).update,
    ).toEqual({
      sessionUpdate: "available_commands_update",
      availableCommands: [
        { name: "review", description: "Review changes" },
        { name: "compact", description: "Compact the session" },
        { name: "aws", description: "AWS observability" },
      ],
    })
    expect(acp.server.prompts).toEqual([
      expect.objectContaining({ text: "/aws check the logs", skills: [{ id: "aws" }] }),
    ])
  })

  test("reports the cost of a session and its subagents (#65616)", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => turn(sessionID, id, stepEnded(sessionID, "msg_assistant")),
    })
    acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 4 }))
    acp.server.sessions.set("ses_child", makeSession("ses_child", { cost: 100, parentID: acp.sessionId }))
    acp.server.sessions.set("ses_grandchild", makeSession("ses_grandchild", { cost: 0.5, parentID: "ses_child" }))
    acp.server.sessions.set("ses_other", makeSession("ses_other", { cost: 1000 }))

    await acp.prompt(acp.sessionId, "delegate")

    expect((await acp.waitForUpdate((item) => item.update.sessionUpdate === "usage_update")).update).toMatchObject({
      cost: { amount: 104.5, currency: "USD" },
    })
  })

  test("completes an edit whose recorded patch cannot be parsed (#54831)", async () => {
    await using dir = await tmpdir()
    await Bun.write(path.resolve(dir.path, "notes.txt"), "world\n")
    // A newline in a file name breaks the patch header the same way. Core writes names unquoted, unlike `diff`.
    const patch = createTwoFilesPatch("NAME", "NAME", "hello\n", "world\n").replaceAll("NAME", "notes.txt\nx")
    await using acp = await startWire({
      onPrompt: ({ sessionID, id }) =>
        turn(
          sessionID,
          id,
          toolStarted(sessionID, "call_edit", "edit"),
          toolCalled(sessionID, "call_edit", { path: "notes.txt", oldString: "hello", newString: "world" }),
          toolSucceeded(
            sessionID,
            "call_edit",
            { files: [{ file: "notes.txt", patch, additions: 1, deletions: 1, status: "modified" }] },
            "edited",
          ),
        ),
    })
    await acp.initialize()
    const session = await acp.newSession(dir.path)

    expect((await acp.prompt(session.sessionId, "edit")).stopReason).toBe("end_turn")
    expect(
      turnUpdates(acp.updates).find(
        (item) => item.update.sessionUpdate === "tool_call_update" && item.update.status === "completed",
      )?.update,
    ).toMatchObject({
      toolCallId: "call_edit",
      content: [{ type: "content", content: { type: "text", text: "edited" } }],
    })
  })

  test("attaches readable file links and references unreadable ones in place", async () => {
    await using dir = await tmpdir()
    const file = pathToFileURL(path.join(dir.path, "notes.md")).href
    const folder = pathToFileURL(path.join(dir.path, "src")).href
    const missing = pathToFileURL(path.join(dir.path, "missing.md")).href
    const image = pathToFileURL(path.join(dir.path, "local.png")).href
    const missingImage = pathToFileURL(path.join(dir.path, "missing.png")).href
    await Bun.write(path.join(dir.path, "notes.md"), "# notes\n")
    await Bun.write(path.join(dir.path, "local.png"), "png")
    await mkdir(path.join(dir.path, "src"))
    await using acp = await startSession()

    const response = await acp.prompt(acp.sessionId, [
      { type: "text", text: "compare" },
      { type: "text", text: "hidden context", annotations: { audience: ["assistant"] } },
      { type: "resource_link", uri: file, name: "notes.md" },
      { type: "resource_link", uri: missing, name: "missing.md" },
      { type: "resource_link", uri: folder, name: "src" },
      { type: "image", data: "", mimeType: "image/png", uri: "https://example.com/remote.png" },
      { type: "image", data: "", mimeType: "image/png", uri: image },
      { type: "image", data: "", mimeType: "image/png", uri: missingImage },
      { type: "text", text: "please" },
    ])

    expect(response.stopReason).toBe("end_turn")
    expect(acp.server.submissions).toEqual([
      {
        kind: "synthetic",
        sessionID: acp.sessionId,
        text: "hidden context",
        description: "ACP embedded context",
        delivery: "steer",
        resume: false,
      },
      expect.objectContaining({
        kind: "prompt",
        text: `compare\n[missing.md](${missing})\n[remote.png](https://example.com/remote.png)\n[missing.png](${missingImage})\nplease`,
        files: [
          { uri: file, name: "notes.md" },
          { uri: folder, name: "src" },
          { uri: image, name: "local.png" },
        ],
      }),
    ])
    expect(
      await rpcError(
        acp.prompt(acp.sessionId, [
          { type: "text", text: "look" },
          { type: "image", data: "", mimeType: "image/png" },
        ]),
      ),
    ).toMatchObject({ code: -32602, message: expect.stringContaining("image content has no data or uri") })
    expect(acp.server.submissions).toHaveLength(2)
  })

  test.each<[string, (sessionID: string) => OpenCodeEventEncoded, object]>([
    [
      "an execution quota failure",
      (sessionID) =>
        failed(sessionID, {
          type: "provider.quota",
          message: "Weekly limit reached",
          status: 429,
          retryAfterMs: 3_600_000,
        }),
      {
        code: -32003,
        message: "Weekly limit reached",
        data: { service: "session", errorName: "provider.quota", status: 429, retryAfterMs: 3_600_000 },
      },
    ],
    [
      "a step quota failure",
      (sessionID) =>
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_quota",
          error: { type: "provider.quota", message: "Monthly limit reached", status: 429 },
        }),
      {
        code: -32003,
        message: "Monthly limit reached",
        data: { service: "session", errorName: "provider.quota", status: 429 },
      },
    ],
    [
      "an execution auth failure",
      (sessionID) => failed(sessionID, { type: "provider.auth", message: "missing key" }),
      { code: -32000 },
    ],
    [
      "a step auth failure",
      (sessionID) =>
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_auth",
          error: { type: "provider.auth", message: "expired" },
        }),
      { code: -32000 },
    ],
    [
      "another execution failure",
      (sessionID) => failed(sessionID, { type: "provider.rate-limit", message: "slow down" }),
      { code: -32603, message: expect.stringContaining("slow down") },
    ],
    [
      "an execution failure with a provider status and retry delay (#65520)",
      (sessionID) =>
        failed(sessionID, {
          type: "provider.rate-limit",
          message: "Rate limit reached",
          status: 429,
          retryAfterMs: 60_000,
        }),
      {
        code: -32603,
        message: "Internal error: Rate limit reached",
        data: { service: "session", errorName: "provider.rate-limit", status: 429, retryAfterMs: 60_000 },
      },
    ],
    [
      "a step failure with a provider status (#65520)",
      (sessionID) =>
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_auth",
          error: { type: "provider.unavailable", message: "Overloaded", status: 503 },
        }),
      { code: -32603, data: { service: "session", errorName: "provider.unavailable", status: 503 } },
    ],
  ])("maps %s to an ACP error", async (_, failure, expected) => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        textDelta(sessionID, "msg_auth", "partial"),
        failure(sessionID),
        succeeded(sessionID),
      ],
    })

    expect(await rpcError(acp.prompt(acp.sessionId, "hello"))).toMatchObject(expected)
  })

  // https://github.com/anomalyco/opencode/issues/67009
  test("sends usage_update before returning a failed turn error", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        stepEnded(sessionID, "msg_1", {
          tokens: { input: 100, output: 20, reasoning: 0, cache: { read: 0, write: 0 } },
        }),
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_2",
          error: { type: "provider.rate-limit", message: "slow down", status: 429 },
          tokens: { input: 120, output: 10, reasoning: 5, cache: { read: 0, write: 0 } },
        }),
        failed(sessionID, { type: "provider.rate-limit", message: "slow down", status: 429 }),
      ],
    })
    await acp.request("session/set_config_option", {
      sessionId: acp.sessionId,
      configId: "model",
      value: "test/second-model",
    })
    acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 1.25 }))

    expect(await rpcError(acp.prompt(acp.sessionId, "hello"))).toMatchObject({
      code: -32603,
      message: expect.stringContaining("slow down"),
    })
    expect(acp.updates.filter((item) => item.update.sessionUpdate === "usage_update")).toEqual([
      {
        sessionId: acp.sessionId,
        update: { sessionUpdate: "usage_update", used: 135, size: 200_000, cost: { amount: 1.25, currency: "USD" } },
      },
    ])
  })

  test("keeps the earlier step's context usage when a later step fails with zero tokens", async () => {
    await using acp = await startSession({
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        stepEnded(sessionID, "msg_1", {
          tokens: { input: 100, output: 20, reasoning: 0, cache: { read: 0, write: 0 } },
        }),
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_2",
          error: { type: "provider.unavailable", message: "Overloaded", status: 503 },
          tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        }),
        failed(sessionID, { type: "provider.unavailable", message: "Overloaded", status: 503 }),
      ],
    })
    await acp.request("session/set_config_option", {
      sessionId: acp.sessionId,
      configId: "model",
      value: "test/second-model",
    })
    acp.server.sessions.set(acp.sessionId, makeSession(acp.sessionId, { cost: 0.5 }))

    expect(await rpcError(acp.prompt(acp.sessionId, "hello"))).toMatchObject({ code: -32603 })
    expect(acp.updates.filter((item) => item.update.sessionUpdate === "usage_update")).toEqual([
      {
        sessionId: acp.sessionId,
        update: { sessionUpdate: "usage_update", used: 120, size: 200_000, cost: { amount: 0.5, currency: "USD" } },
      },
    ])
  })

  test("session/cancel during prompt setup or before admission returns cancelled", async () => {
    await using dir = await tmpdir()
    await Bun.write(path.join(dir.path, "notes.md"), "# notes\n")
    const aborted = Promise.withResolvers<void>()
    await using acp = await startSession({
      onPrompt: ({ signal }) =>
        new Promise<void>((resolve) => {
          signal.addEventListener(
            "abort",
            () => {
              aborted.resolve()
              resolve()
            },
            { once: true },
          )
        }),
    })

    // The linked file's readability check holds the prompt in setup, before it submits.
    const preparing = acp.prompt(acp.sessionId, [
      { type: "resource_link", uri: pathToFileURL(path.join(dir.path, "notes.md")).href, name: "notes.md" },
    ])
    await acp.notify("session/cancel", { sessionId: acp.sessionId })

    expect(await preparing).toEqual({ stopReason: "cancelled", _meta: {} })
    expect(acp.server.submissions).toEqual([])

    const prompt = acp.prompt(acp.sessionId, "hello")
    await acp.until(() => acp.server.submissions.length === 1, "prompt submission")
    await acp.notify("session/cancel", { sessionId: acp.sessionId })

    expect(await prompt).toEqual({ stopReason: "cancelled", _meta: {} })
    await aborted.promise
    expect(acp.server.interrupts).toEqual([acp.sessionId])
  })

  test("session/cancel forwards the server's wind-down before resolving cancelled", async () => {
    await using acp = await startSession({
      capabilities: { compaction: {} },
      onPrompt: ({ sessionID, id, text }) =>
        text === "again"
          ? turn(sessionID, id)
          : [
              delivered(sessionID, id),
              toolStarted(sessionID, "call_sleep", "shell"),
              toolCalled(sessionID, "call_sleep", { command: "sleep 60" }),
              durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
              textDelta(sessionID, "msg_held", "working"),
            ],
      onInterrupt: ({ sessionID }) => [
        toolFailed(sessionID, "call_sleep", { error: { type: "aborted", message: "interrupted" } }),
        durableEvent("session.compaction.failed", {
          sessionID,
          reason: "manual",
          error: { type: "compaction.interrupted", message: "Compaction was interrupted" },
        }),
        durableEvent("session.step.failed", {
          sessionID,
          assistantMessageID: "msg_held",
          error: { type: "aborted", message: "interrupted" },
          cost: 0,
          tokens: { ...tokens(), input: 30, output: 3 },
        }),
        interrupted(sessionID),
      ],
    })

    const prompt = acp.prompt(acp.sessionId, "hello")
    await admitted(acp, acp.sessionId)
    await acp.notify("session/cancel", { sessionId: acp.sessionId })

    expect(await prompt).toEqual({
      stopReason: "cancelled",
      usage: { inputTokens: 30, outputTokens: 3, totalTokens: 33 },
      _meta: {},
    })
    const before = receivedBeforeResponse(acp)
    expect(before).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ sessionUpdate: "tool_call_update", toolCallId: "call_sleep", status: "failed" }),
        expect.objectContaining({ sessionUpdate: "usage_update", used: 33 }),
      ]),
    )
    expect(before.filter((update) => update.sessionUpdate === "compaction_update")).toMatchObject([
      { status: "in_progress" },
      { status: "cancelled", summary: null },
    ])
    expect(acp.server.interrupts).toEqual([acp.sessionId])
    expect((await acp.prompt(acp.sessionId, "again")).stopReason).toBe("end_turn")
  })

  test("stops waiting for a wind-down that never ends and fails the tools left running", async () => {
    await using acp = await startSession({
      capabilities: { compaction: {} },
      cancelDrainTimeout: "50 millis",
      onPrompt: ({ sessionID, id }) => [
        delivered(sessionID, id),
        toolStarted(sessionID, "call_stuck", "shell"),
        toolCalled(sessionID, "call_stuck", { command: "sleep 60" }),
        durableEvent("session.compaction.started", { sessionID, reason: "manual", inputID: id }),
        ephemeralEvent("session.compaction.delta", { sessionID, text: "partial" }),
        textDelta(sessionID, "msg_held", "working"),
      ],
    })

    const prompt = acp.prompt(acp.sessionId, "hello")
    await admitted(acp, acp.sessionId)
    await acp.notify("session/cancel", { sessionId: acp.sessionId })

    expect(await prompt).toEqual({ stopReason: "cancelled", _meta: {} })
    const compactionId = acp.server.prompts[0]?.id
    const before = receivedBeforeResponse(acp)
    expect(before).toContainEqual(
      expect.objectContaining({
        sessionUpdate: "tool_call_update",
        toolCallId: "call_stuck",
        status: "failed",
        rawOutput: expect.objectContaining({ error: "Cancelled" }),
      }),
    )
    expect(before.filter((update) => update.sessionUpdate.startsWith("compaction_"))).toEqual([
      { sessionUpdate: "compaction_update", compactionId, status: "in_progress" },
      { sessionUpdate: "compaction_summary_chunk", compactionId, content: { type: "text", text: "partial" } },
      { sessionUpdate: "compaction_update", compactionId, status: "cancelled", summary: null },
    ])
  })

  test("streams a later wake after cancelling a prompt without a tracked child or shell", async () => {
    await using acp = await startSession(held)
    const sessionID = acp.sessionId
    const prompt = acp.prompt(sessionID, "hold")
    await admitted(acp, sessionID)
    await acp.notify("session/cancel", { sessionId: sessionID })
    expect(await prompt).toMatchObject({ stopReason: "cancelled" })

    acp.server.send(...turn(sessionID, "msg_notice", textDelta(sessionID, "msg_wake", "after cancel")))
    await acp.waitForUpdate(({ update }) => update.sessionUpdate === "agent_message_chunk" && update.content.type === "text" && update.content.text === "after cancel")
  })

  test("$/cancel_request on the prompt request cancels the turn like session/cancel", async () => {
    await using acp = await startSession(held)
    const controller = new AbortController()

    const prompt = acp.prompt(acp.sessionId, "hold", controller.signal)
    await admitted(acp, acp.sessionId)
    controller.abort()

    expect(await prompt).toMatchObject({ stopReason: "cancelled" })
    expect(acp.server.interrupts).toEqual([acp.sessionId])
    expect((await acp.prompt(acp.sessionId, "again")).stopReason).toBe("end_turn")
  })

  test.each(["session/close", "session/delete"] as const)(
    "%s settles the active turn before responding and detaches only that session",
    async (method) => {
      await using acp = await startSession(held)
      const other = await acp.newSession()

      const order: string[] = []
      const prompt = acp.prompt(acp.sessionId, "hold").then((result) => {
        order.push("prompt")
        return result
      })
      await admitted(acp, acp.sessionId)
      const response = await acp.request(method, { sessionId: acp.sessionId }).then((result) => {
        order.push(method)
        return result
      })

      expect(response).toEqual({})
      expect(await prompt).toMatchObject({ stopReason: "cancelled" })
      expect(order).toEqual(["prompt", method])
      expect(acp.server.interrupts).toEqual([acp.sessionId])
      expect(acp.server.sessions.has(acp.sessionId)).toBe(method === "session/close")
      expect(await rpcError(acp.prompt(acp.sessionId, "again"))).toMatchObject({
        code: -32602,
        data: { sessionId: acp.sessionId },
      })
      expect((await acp.prompt(other.sessionId, "still here")).stopReason).toBe("end_turn")

      expect((await acp.prompt(other.sessionId, "/review now")).stopReason).toBe("end_turn")
      await acp.request("session/close", { sessionId: other.sessionId })
      expect(acp.server.interrupts).toEqual([acp.sessionId, other.sessionId])
    },
  )
})

// The server answered admission before streaming the chunk, and this request round-trips through the server after it,
// so the agent has observed admission before the test cancels.
async function admitted(acp: Wire, sessionId: string) {
  await acp.waitForUpdate((item) => item.update.sessionUpdate === "agent_message_chunk")
  await acp.request("session/set_mode", { sessionId, modeId: "build" })
}

const isCancelledResponse = Schema.is(
  Schema.Struct({ result: Schema.Struct({ stopReason: Schema.Literal("cancelled") }) }),
)

// Session updates the client received before the cancelled prompt response.
function receivedBeforeResponse(acp: Wire) {
  const response = acp.received.findIndex(isCancelledResponse)
  expect(response).toBeGreaterThan(-1)
  const count = acp.received
    .slice(0, response)
    .filter((message) => "method" in message && message.method === "session/update").length
  return acp.updates.slice(0, count).map((item) => item.update)
}

function trimmed(file: string, before: string, after: string) {
  const recorded = fileDiff(file, before, after)
  const lines = recorded.patch.split("\n")
  const body = lines.filter((line) => /^[ +-]/.test(line) && !line.startsWith("---") && !line.startsWith("+++"))
  const indent = body.reduce((result, line) => {
    const value = line.slice(1)
    if (value.trim().length === 0) return result
    return Math.min(result, value.match(/^(\s*)/)?.[1].length ?? result)
  }, Infinity)
  if (indent === Infinity || indent === 0) return recorded
  return {
    ...recorded,
    patch: lines
      .map((line) =>
        /^[ +-]/.test(line) && !line.startsWith("---") && !line.startsWith("+++")
          ? line[0] + line.slice(1 + indent)
          : line,
      )
      .join("\n"),
  }
}

function turnUpdates(updates: readonly SessionNotification[]) {
  return updates.filter(
    (item) => item.update.sessionUpdate !== "available_commands_update" && item.update.sessionUpdate !== "usage_update",
  )
}
