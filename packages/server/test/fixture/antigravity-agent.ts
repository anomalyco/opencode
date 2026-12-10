// A stateful ACP peer. Its first session is also used by catalog discovery, without a prompt.
// State lives in the working directory so a killed process can be resumed like a real agent.
import { createInterface } from "node:readline"
import { join } from "node:path"

const statePath = (id: string) => join(process.cwd(), `.acp-fixture-${id}.json`)
const fresh = () => ({ sessionId: crypto.randomUUID(), transcript: [] as string[], invalid: false })
let state = fresh()
const writeState = () => Bun.write(statePath(state.sessionId), JSON.stringify(state))

let model = ""
let reportedLimit: number | undefined
let permission: string | number | undefined
// Setup usage_update can be deferred so a test can prove the client does not attribute it to a turn.
let pendingUsage: { size: number; when: "on-prompt" | "after-output" } | undefined
const limitFor = (id: string) => (id.startsWith("new-model") ? 1_000_000 : 524_288)
const usageBehavior = async () => (await Bun.file(".acp-fixture-usage").text().catch(() => "")).trim()
const emitUsage = (size: number) => {
  reportedLimit = size
  update({ sessionUpdate: "usage_update", used: 0, size })
}
const emitLimit = (id: string) => {
  const size = limitFor(id)
  if (reportedLimit === size) return
  emitUsage(size)
}
const flushPendingUsage = (when: "on-prompt" | "after-output") => {
  if (pendingUsage?.when !== when) return
  emitUsage(pendingUsage.size)
  pendingUsage = undefined
}
let permissionTool = "read"
const send = (message: object) => console.log(JSON.stringify({ jsonrpc: "2.0", ...message }))
const reply = (id: string | number, result: object) => send({ id, result })
const update = (update: object) => send({ method: "session/update", params: { sessionId: state.sessionId, update } })
const text = (text: string) => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } })

for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line)
  if (
    (request.method === "initialize" || request.method === "session/set_model") &&
    (await Bun.file(".acp-fixture-block-rpc")
      .text()
      .catch(() => "")) === request.method
  ) {
    await Bun.write(".acp-fixture-blocked-pid", String(process.pid))
    continue
  }
  if (request.id === "permission" && permission !== undefined) {
    const accepted = request.result.outcome.optionId === "yes"
    const result = {
      sessionUpdate: "tool_call_update",
      toolCallId: permissionTool,
      status: accepted ? "completed" : "failed",
      rawOutput: accepted ? "ACP_TOOL_RESULT" : "denied",
    }
    update(result)
    update(result)
    text(`permission:${accepted}`)
    reply(permission, { stopReason: "end_turn" })
    permission = undefined
    continue
  }
  switch (request.method) {
    case "initialize":
      reply(request.id, {
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: true,
          promptCapabilities: { image: true },
          sessionCapabilities: { resume: {} },
        },
      })
      break
    case "session/new":
      state = fresh()
      await writeState()
      reply(request.id, {
        sessionId: state.sessionId,
        configOptions: [
          {
            id: "model",
            type: "select",
            category: "model",
            name: "Model",
            currentValue: "gemini-4-neon",
            options: [{ value: "gemini-4-neon", name: "Gemini 4 Neon" }],
          },
          {
            id: "thought_level",
            type: "select",
            category: "thought_level",
            name: "Thinking Level",
            currentValue: "high",
            options: [
              { value: "low", name: "Low" },
              { value: "high", name: "High" },
              { value: "xhigh", name: "Extra" },
            ],
          },
        ],
        models: {
          currentModelId: "gemini-one",
          availableModels: [
            { modelId: "gemini-one", name: "Gemini One" },
            { modelId: "gemini-two", name: "Gemini Two" },
            { modelId: "gemini-unavailable", name: "Unavailable After Discovery" },
            { modelId: "gemini-4-neon-low", name: "Gemini 4 Neon (Low)" },
            { modelId: "gemini-4-neon-high", name: "Gemini 4 Neon (High)" },
            { modelId: "gemini-4-neon-xhigh", name: "Unrelated Offering" },
            { modelId: "new-model-high", name: "New Model (High)" },
            { modelId: "new-model-low", name: "New Model (Low)" },
          ],
        },
      })
      reportedLimit = undefined
      emitLimit("gemini-one")
      break
    case "session/resume":
    case "session/load": {
      const saved = await Bun.file(statePath(request.params.sessionId))
        .json()
        .catch(() => undefined)
      if (!saved || saved.invalid) {
        send({ id: request.id, error: { code: -32602, message: "Session not found" } })
        break
      }
      state = saved
      reply(request.id, {})
      break
    }
    case "session/set_model":
      if (state.invalid) {
        send({ id: request.id, error: { code: -32602, message: "Session not found" } })
        break
      }
      if (request.params.modelId === "gemini-unavailable") {
        send({ id: request.id, error: { code: -32602, message: "The selected model is not available" } })
        break
      }
      model = request.params.modelId
      reply(request.id, {})
      const behavior = await usageBehavior()
      if (behavior === "on-prompt" || behavior === "after-output") {
        // The after-output sentinel proves the documented limitation: once the turn produced
        // output, ACP cannot tell this notification from the turn's own.
        pendingUsage = { size: behavior === "after-output" ? 777_777 : limitFor(model), when: behavior }
        break
      }
      emitLimit(model)
      break
    case "session/prompt": {
      const input = request.params.prompt.map((part: { text?: string }) => part.text).join("\n")
      state.transcript.push(input)
      await writeState()
      // Arrives after the prompt frame was written but before any output for the turn.
      flushPendingUsage("on-prompt")
      if (input.includes("Output only the summary.")) {
        const behavior = await Bun.file(".acp-fixture-compaction")
          .text()
          .catch(() => "")
        if (behavior === `disconnect:${state.sessionId}`) process.exit(17)
        if (behavior === "hang") {
          await Bun.write(".acp-fixture-compact-pid", String(process.pid))
          break
        }
        if (behavior === "truncate") {
          text("ACP_PARTIAL_SUMMARY")
          reply(request.id, { stopReason: "max_tokens" })
          break
        }
        if (behavior === "quota") {
          text("\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 6h.\n")
          reply(request.id, { stopReason: "end_turn" })
          break
        }
        text(`ACP_COMPACTION_SUMMARY:${model}:${state.sessionId}`)
        reply(request.id, { stopReason: "end_turn" })
        break
      }
      if (input.includes("Reply with only a different title.")) {
        const titleBehavior = await Bun.file(".acp-fixture-title")
          .text()
          .catch(() => "")
        if (titleBehavior === "quota") {
          text("\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 6h.\n")
          reply(request.id, { stopReason: "end_turn" })
          break
        }
        text("ACP Regenerated Title")
        reply(request.id, { stopReason: "end_turn" })
        break
      }
      if (input.includes("Reply with only a short title.")) {
        const titleBehavior = await Bun.file(".acp-fixture-title")
          .text()
          .catch(() => "")
        if (titleBehavior === "quota") {
          await Bun.write(".acp-fixture-title-quota", "seen")
          text("\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 6h.\n")
          reply(request.id, { stopReason: "end_turn" })
          break
        }
        if (input.includes("refuse-title")) {
          text("I cannot title this session")
          reply(request.id, { stopReason: "refusal" })
          break
        }
        if (input.includes("hang-title")) {
          await Bun.write(".acp-fixture-title-pid", String(process.pid))
          break
        }
        text("ACP Generated Title")
        reply(request.id, { stopReason: "end_turn" })
        break
      }
      text(`${model}:${state.sessionId}:${input}`)
      // Arrives once the turn has produced output, where ACP cannot tell it from the turn's own.
      flushPendingUsage("after-output")
      if (
        request.params.prompt.some(
          (part: { type: string; mimeType?: string }) => part.type === "image" && part.mimeType === "image/png",
        )
      )
        text("fixture received PNG")
      if (input.includes("permission case:")) {
        // The request's tool call is the JSON after the marker, so a test can probe any permission mapping.
        const toolCall = JSON.parse(input.slice(input.lastIndexOf("permission case:") + "permission case:".length))
        permission = request.id
        permissionTool = toolCall.toolCallId
        send({
          id: "permission",
          method: "session/request_permission",
          params: {
            sessionId: state.sessionId,
            toolCall,
            options: [
              { kind: "allow_always", name: "Always", optionId: "always" },
              { kind: "allow_once", name: "Allow", optionId: "yes" },
              { kind: "reject_always", name: "Never", optionId: "never" },
              { kind: "reject_once", name: "Reject", optionId: "no" },
            ],
          },
        })
        break
      }
      if (input.endsWith("ask permission") || input.endsWith("ask permission before crash")) {
        permission = request.id
        permissionTool = "read"
        send({
          id: "permission",
          method: "session/request_permission",
          params: {
            sessionId: state.sessionId,
            toolCall: {
              title: "Read fixture",
              toolCallId: "read",
              kind: "read",
              rawInput: { fixturePID: process.pid },
              // Reading .env asks under the default rules, like OpenCode's own read tool.
              locations: [{ path: join(process.cwd(), ".env") }],
            },
            options: [
              { kind: "allow_always", name: "Always", optionId: "always" },
              { kind: "allow_once", name: "Allow", optionId: "yes" },
              { kind: "reject_always", name: "Never", optionId: "never" },
              { kind: "reject_once", name: "Reject", optionId: "no" },
            ],
          },
        })
        break
      }
      if (input.endsWith("recall")) text(`remembered:${state.transcript.join(" | ")}`)
      if (input.endsWith("wait for cancel")) {
        await Bun.write(".acp-fixture-hung-pid", String(process.pid))
        // Ignore cancellation, including the prompt response. The client must reap this peer.
        break
      }
      if (input.endsWith("exit immediately")) process.exit(17)
      if (
        input.endsWith("report usage and shell") ||
        input.endsWith("report failed shell") ||
        input.endsWith("hang during write failure")
      ) {
        if (input.endsWith("hang during write failure")) await Bun.write(".acp-fixture-write-pid", String(process.pid))
        update({
          sessionUpdate: "tool_call",
          toolCallId: "cmd-1",
          name: "run_command",
          kind: "execute",
          title: "echo hi",
          rawInput: { CommandLine: "echo hi", toolSummary: "Say hi", WaitMsBeforeAsync: 5000 },
        })
        if (input.endsWith("hang during write failure")) break
        update({
          sessionUpdate: "tool_call_update",
          toolCallId: "cmd-1",
          status: input.endsWith("report failed shell") ? "failed" : "completed",
          rawOutput: { output: "hi\n", exit_code: input.endsWith("report failed shell") ? 3 : 0 },
        })
        update({ sessionUpdate: "usage_update", used: 52000, size: 1048576 })
        reply(request.id, {
          stopReason: "end_turn",
          usage: {
            inputTokens: 10000,
            outputTokens: 2000,
            cachedReadTokens: 490000,
            cachedWriteTokens: 0,
            thoughtTokens: 500,
            totalTokens: 502000,
          },
        })
        break
      }
      if (input.endsWith("report high usage")) {
        // A real agent produces output before its usage_update; the client only accepts one after that.
        text(`${model}:${state.sessionId}:${input}`)
        update({ sessionUpdate: "usage_update", used: 90000, size: 100000 })
        reply(request.id, { stopReason: "end_turn" })
        break
      }
      state.invalid = input.endsWith("expire after this")
      await writeState()
      reply(request.id, { stopReason: "end_turn" })
      if (input.endsWith("exit after reply")) process.exit(0)
      break
    }
    case "session/cancel":
      text("late fixture output after cancel")
      break
  }
}
