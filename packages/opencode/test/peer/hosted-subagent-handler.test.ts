import { describe, expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { Agent } from "@/agent/agent"
import { Config } from "@/config/config"
import { Permission } from "@/permission"
import { Provider } from "@/provider/provider"
import { buildHostedSubagentEnvelope } from "@/peer/delegate"
import { handleHostedSubagent } from "@/peer/hosted-subagent"
import { Session } from "@/session/session"
import { SessionPrompt } from "@/session/prompt"
import { SessionID } from "@/session/schema"

const hostID = SessionID.make("ses_host")
const childID = SessionID.make("ses_child")
const host = { id: hostID, agent: "build" } as Session.Info
const child = { id: childID, agent: "build", parentID: hostID } as Session.Info

type PromptCall = { sessionID: SessionID; text: string }
type CreateCall = { parentID?: SessionID; title?: string; agent?: string; permission?: unknown }

function layers(input: { host?: Session.Info; promptCalls: PromptCall[]; createCalls: CreateCall[] }) {
  const session = Layer.mock(Session.Service)({
    get: (id) => (id === hostID && input.host ? Effect.succeed(input.host) : Effect.fail("missing" as never)),
    create: (createInput) => {
      input.createCalls.push({
        parentID: createInput?.parentID,
        title: createInput?.title,
        agent: createInput?.agent,
        permission: createInput?.permission,
      })
      return Effect.succeed(child)
    },
  })
  const prompt = Layer.mock(SessionPrompt.Service)({
    prompt: (promptInput) => {
      input.promptCalls.push({
        sessionID: promptInput.sessionID,
        text: promptInput.parts
          .filter((part) => part.type === "text")
          .map((part) => (part as { text?: string }).text ?? "")
          .join("\n"),
      })
      return Effect.succeed(undefined as never)
    },
  })
  return Layer.mergeAll(
    session,
    prompt,
    Layer.mock(Agent.Service)({}),
    Layer.mock(Config.Service)({}),
    Layer.mock(Permission.Service)({}),
    Layer.mock(Provider.Service)({}),
  )
}

const requestText = buildHostedSubagentEnvelope({
  taskID: "t1",
  callerID: "ses_caller",
  description: "Review the diff",
  prompt: "Read src/x.ts",
  cwd: "/repo",
  replyTo: "opencode:Host",
  replyTool: "send_peer_message",
  deadlineMs: 600_000,
})

describe("handleHostedSubagent", () => {
  test("refuses a message that is not a hosted request", async () => {
    const promptCalls: PromptCall[] = []
    const createCalls: CreateCall[] = []
    const result = await Effect.runPromise(
      handleHostedSubagent({ text: "plain", targetSessionID: hostID }).pipe(
        Effect.provide(layers({ host, promptCalls, createCalls })),
      ),
    )

    expect(result).toEqual({ result: undefined, refused: true })
    expect(createCalls).toEqual([])
    expect(promptCalls).toEqual([])
  })

  test("refuses when the host session is missing", async () => {
    const promptCalls: PromptCall[] = []
    const createCalls: CreateCall[] = []
    const result = await Effect.runPromise(
      handleHostedSubagent({ text: requestText, targetSessionID: hostID }).pipe(
        Effect.provide(layers({ promptCalls, createCalls })),
      ),
    )

    expect(result).toEqual({ result: undefined, refused: true })
    expect(createCalls).toEqual([])
    expect(promptCalls).toEqual([])
  })

  test("creates a child session and prompts both host and child", async () => {
    const promptCalls: PromptCall[] = []
    const createCalls: CreateCall[] = []
    const result = await Effect.runPromise(
      handleHostedSubagent({ text: requestText, targetSessionID: hostID }).pipe(
        Effect.provide(layers({ host, promptCalls, createCalls })),
      ),
    )

    expect(result).toEqual({ result: "", refused: false })
    expect(createCalls).toEqual([
      {
        parentID: hostID,
        title: "[hosted] Review the diff",
        agent: "build",
        permission: undefined,
      },
    ])
    expect(promptCalls.map((call) => call.sessionID)).toEqual([hostID, childID])
    expect(promptCalls[0].text).toBe("[hosted] Task t1 for session ses_caller completed.")
    expect(promptCalls[1].text).toBe(requestText)
  })
})
