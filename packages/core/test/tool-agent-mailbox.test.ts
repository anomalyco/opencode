import { describe, expect, test } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { AgentMailbox } from "@opencode/core/agent-mailbox"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { Tool } from "@opencode/core/tool"
import { AgentMailboxTool } from "@opencode/core/tool/plugin/agent-mailbox"
import { Model } from "@opencode/schema/model"
import { Effect, type JsonSchema, Result } from "effect"
import fs from "fs"
import os from "os"
import path from "path"
import { testEffect } from "./lib/effect"
import { executeTool, toolIdentity, type ToolExecution } from "./lib/tool"
import { makePluginTestLayer } from "./plugin/fixture"

// Sessions need their directory to exist.
const ref = Location.Ref.make({
  directory: AbsolutePath.make(fs.mkdtempSync(path.join(os.tmpdir(), "agent-mailbox-"))),
})

const flags = Flag.testLayer([], { overrides: "agent_mailbox" })
const it = testEffect(
  makePluginTestLayer(undefined, undefined, [SessionExecution.node.replace(SessionExecution.noopLayer), Flag.node.replace(flags)]),
)
const disabledIt = testEffect(
  makePluginTestLayer(undefined, undefined, [SessionExecution.node.replace(SessionExecution.noopLayer)]),
)

const setup = Effect.gen(function* () {
  const agents = yield* Agent.Service
  const sessions = yield* Session.Service
  const registry = yield* Tool.Service
  const hooks = yield* PluginHooks.Service
  yield* AgentMailboxTool.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
  yield* agents.transform((editor) => editor.update(Agent.defaultID, (agent) => void (agent.mode = "primary")))
  const root = () => sessions.create({ location: ref })
  const child = (parentID: Session.ID, title?: string) =>
    sessions.create({ parentID, ...(title === undefined ? {} : { title }) })
  const call = (sessionID: Session.ID, input: Record<string, unknown>) =>
    executeTool(registry, {
      sessionID,
      ...toolIdentity,
      call: { type: "tool-call", id: "call-agent-message", name: AgentMailbox.toolName, input },
    })
  const tool = () => ({ description: "mailbox", input: {} as JsonSchema.JsonSchema })
  const context = (sessionID: Session.ID) => ({
    sessionID,
    agent: Agent.defaultID,
    model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("test") }),
    system: [],
    messages: [],
    tools: { [AgentMailbox.toolName]: tool() },
    options: {},
  })
  const step = (sessionID: Session.ID) =>
    hooks.trigger("session", "experimental.step", { sessionID, first: true, messages: [] })
  return { root, child, call, context, step }
})

const text = (result: ToolExecution) =>
  (result.content ?? []).map((part) => (part.type === "text" ? part.text : "")).join("")

describe("agent mailbox tool", () => {
  it.effect("shows agent_message to subagents and hides it from top-level sessions", () =>
    Effect.gen(function* () {
      const { root, child, context } = yield* setup
      const hooks = yield* PluginHooks.Service
      const parent = yield* root()
      const subagent = yield* child(parent.id)
      const parentEvent = context(parent.id)
      yield* hooks.trigger("session", "context", parentEvent)
      expect(parentEvent.tools[AgentMailbox.toolName]).toBeUndefined()
      const childEvent = context(subagent.id)
      yield* hooks.trigger("session", "context", childEvent)
      expect(childEvent.tools[AgentMailbox.toolName]).toBeDefined()
    }),
  )

  disabledIt.effect("registers nothing while the agent_mailbox flag is off", () =>
    Effect.gen(function* () {
      yield* AgentMailboxTool.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
      const registry = yield* Tool.Service
      const snapshot = yield* registry.snapshot(undefined)
      expect(snapshot.definitions.some((definition) => definition.name === AgentMailbox.toolName)).toBe(false)
    }),
  )

  it.effect("sends direct mail from the calling session and inbox drains it once", () =>
    Effect.gen(function* () {
      const { root, child, call } = yield* setup
      const parent = yield* root()
      const sender = yield* child(parent.id)
      const recipient = yield* child(parent.id)
      const sent = yield* call(sender.id, {
        action: "send",
        to: recipient.id,
        body: "  hello there  ",
        kind: "question",
      })
      expect(sent.status).toBe("completed")
      expect(sent.output).toMatchObject({
        action: "send",
        sent: { id: 1, from: sender.id, to: recipient.id, body: "hello there", kind: "question" },
      })
      expect(text(sent)).toContain(`sent #1 to ${recipient.id}`)

      const inbox = yield* call(recipient.id, { action: "inbox" })
      expect(inbox.output).toEqual({
        action: "inbox",
        messages: [{ id: 1, from: sender.id, to: recipient.id, body: "hello there", kind: "question" }],
      })
      expect(text(inbox)).toContain(`#1 [question] ${sender.id} -> ${recipient.id}: hello there`)
      expect(inbox.metadata).toEqual({ count: 1 })

      expect((yield* call(recipient.id, { action: "inbox" })).output).toEqual({ action: "inbox", messages: [] })
      expect((yield* call(sender.id, { action: "inbox" })).output).toEqual({ action: "inbox", messages: [] })
    }),
  )

  it.effect("history shows sent and received mail without marking it read", () =>
    Effect.gen(function* () {
      const { root, child, call } = yield* setup
      const parent = yield* root()
      const sender = yield* child(parent.id)
      const recipient = yield* child(parent.id)
      yield* call(sender.id, { action: "send", to: recipient.id, body: "still unread" })

      const history = yield* call(recipient.id, { action: "history" })
      expect(history.output).toMatchObject({ action: "history", messages: [{ body: "still unread" }] })
      expect((yield* call(recipient.id, { action: "inbox" })).output).toMatchObject({
        messages: [{ body: "still unread" }],
      })
      expect((yield* call(sender.id, { action: "history" })).output).toMatchObject({
        messages: [{ from: sender.id, to: recipient.id }],
      })
    }),
  )

  it.effect("broadcasts reach every other participant, including the parent", () =>
    Effect.gen(function* () {
      const { root, child, call, step } = yield* setup
      const parent = yield* root()
      const sender = yield* child(parent.id)
      const first = yield* child(parent.id)
      const second = yield* child(parent.id)
      const sent = yield* call(sender.id, { action: "send", to: AgentMailbox.broadcast, body: "all hands" })
      expect(sent.output).toMatchObject({ action: "send", sent: { to: "*", kind: "note" } })
      const inbox = (sessionID: Session.ID) =>
        call(sessionID, { action: "inbox" }).pipe(Effect.map((result) => result.output))
      expect((yield* inbox(first.id)).messages).toHaveLength(1)
      expect((yield* inbox(second.id)).messages).toHaveLength(1)
      expect((yield* inbox(sender.id)).messages).toEqual([])
      // The parent has no mailbox tool, so its broadcast mail arrives before its next step without a reply hint.
      const delivered = yield* step(parent.id)
      expect(delivered.messages).toHaveLength(1)
      expect(delivered.messages[0]?.text).toContain("all hands")
      expect(delivered.messages[0]?.text).not.toContain(`Reply with the ${AgentMailbox.toolName} tool`)
    }),
  )

  it.effect("lists participants with their role, status and title", () =>
    Effect.gen(function* () {
      const { root, child, call } = yield* setup
      const parent = yield* root()
      const first = yield* child(parent.id, "Alpha")
      const second = yield* child(parent.id, "Beta")
      const result = yield* call(first.id, { action: "participants" })
      const participants = result.output.participants as ReadonlyArray<Record<string, unknown>>
      expect(participants[0]).toMatchObject({ sessionID: parent.id, role: "parent", status: "idle" })
      expect(participants.find((participant) => participant.sessionID === first.id)).toMatchObject({
        role: "self",
        status: "idle",
        title: "Alpha",
      })
      expect(participants.find((participant) => participant.sessionID === second.id)).toMatchObject({
        role: "sibling",
        status: "idle",
        title: "Beta",
      })
      expect(participants).toHaveLength(3)
    }),
  )

  it.effect("rejects unknown recipients, self-mail, blank or oversized bodies and root callers", () =>
    Effect.gen(function* () {
      const { root, child, call } = yield* setup
      const parent = yield* root()
      const sender = yield* child(parent.id)
      const recipient = yield* child(parent.id)
      const unknown = yield* call(sender.id, {
        action: "send",
        to: Session.ID.make("ses_missing"),
        body: "hi",
      })
      expect(unknown.status).toBe("error")
      expect(unknown.error?.message).toContain("unknown mailbox recipient: ses_missing")
      expect(unknown.error?.message).toContain(sender.id)
      expect(unknown.error?.message).toContain(recipient.id)

      const self = yield* call(sender.id, { action: "send", to: sender.id, body: "hi" })
      expect(self.status).toBe("error")
      expect(self.error?.message).toContain("sender and recipient must differ")

      const blank = yield* call(sender.id, { action: "send", to: recipient.id, body: "   " })
      expect(blank.status).toBe("error")
      expect(blank.error?.message).toContain("message body must be 1-4000 characters")

      const oversized = yield* call(sender.id, {
        action: "send",
        to: recipient.id,
        body: "x".repeat(AgentMailbox.limits.body + 1),
      })
      expect(oversized.status).toBe("error")
      expect(oversized.error?.message).toContain("message body must be 1-4000 characters")

      const missingTo = yield* call(sender.id, { action: "send", body: "hi" })
      expect(missingTo.status).toBe("error")
      expect(missingTo.error?.message).toContain("recipient must be a participant id")

      const fromRoot = yield* call(parent.id, { action: "participants" })
      expect(fromRoot.status).toBe("error")
      expect(fromRoot.error?.message).toContain("only available to subagents")
    }),
  )

  it.effect("delivers unread mail before the recipient's next step and never twice", () =>
    Effect.gen(function* () {
      const { root, child, call, step } = yield* setup
      const parent = yield* root()
      const sender = yield* child(parent.id)
      const recipient = yield* child(parent.id)
      expect((yield* step(recipient.id)).messages).toEqual([])

      yield* call(sender.id, { action: "send", to: recipient.id, body: "ping", kind: "question" })
      const delivered = yield* step(recipient.id)
      expect(delivered.messages).toHaveLength(1)
      expect(delivered.messages[0]).toMatchObject({
        description: "Agent mailbox (1 unread)",
        metadata: { source: "agent_mailbox", messageIDs: [1] },
      })
      expect(delivered.messages[0]?.text).toContain(`#1 [question] ${sender.id} -> ${recipient.id}: ping`)
      expect(delivered.messages[0]?.text).toContain(`Reply with the ${AgentMailbox.toolName} tool`)
      expect((yield* step(recipient.id)).messages).toEqual([])
      expect((yield* call(recipient.id, { action: "inbox" })).output).toEqual({ action: "inbox", messages: [] })

      // Draining with the inbox action also keeps the next step from repeating mail.
      yield* call(sender.id, { action: "send", to: recipient.id, body: "already read" })
      expect((yield* call(recipient.id, { action: "inbox" })).output).toMatchObject({
        messages: [{ body: "already read" }],
      })
      expect((yield* step(recipient.id)).messages).toEqual([])

      // A broadcast reaches the parent's next step and other siblings, never the sender.
      yield* call(sender.id, { action: "send", to: AgentMailbox.broadcast, body: "broadcast" })
      const parentDelivery = yield* step(parent.id)
      expect(parentDelivery.messages).toHaveLength(1)
      expect(parentDelivery.messages[0]?.text).not.toContain(`Reply with the ${AgentMailbox.toolName} tool`)
      expect((yield* step(parent.id)).messages).toEqual([])
      expect((yield* step(sender.id)).messages).toEqual([])
      expect((yield* step(recipient.id)).messages).toHaveLength(1)
    }),
  )

  it.effect("keeps the caller listed and lets it message siblings beyond the participant cap", () =>
    Effect.gen(function* () {
      const { root, child, call, step } = yield* setup
      const parent = yield* root()
      const children = []
      for (let index = 0; index <= AgentMailbox.limits.participants; index++) {
        children.push(yield* child(parent.id, `Worker ${index}`))
      }
      const newest = children.at(-1)!
      const listed = yield* call(newest.id, { action: "participants" })
      expect(listed.status).toBe("completed")
      const participants = listed.output.participants as ReadonlyArray<Record<string, unknown>>
      expect(participants).toHaveLength(AgentMailbox.limits.participants)
      expect(participants[0]).toMatchObject({ sessionID: parent.id, role: "parent" })
      expect(participants.find((participant) => participant.sessionID === newest.id)).toMatchObject({ role: "self" })

      const listedIDs = new Set(participants.map((participant) => String(participant.sessionID)))
      const outside = children.find((candidate) => candidate.id !== newest.id && !listedIDs.has(candidate.id))
      expect(outside).toBeDefined()
      const sent = yield* call(newest.id, { action: "send", to: outside!.id, body: "beyond the cap" })
      expect(sent.status).toBe("completed")
      expect(text(sent)).toContain(`sent #1 to ${outside!.id}`)
      const delivered = yield* step(outside!.id)
      expect(delivered.messages).toHaveLength(1)
      expect(delivered.messages[0]?.text).toContain("beyond the cap")
    }),
  )
})

describe("AgentMailbox.Mailbox", () => {
  test("enforces participant, recipient, body and message bounds", () => {
    const mailbox = new AgentMailbox.Mailbox()
    const first = Session.ID.make("ses_first")
    const second = Session.ID.make("ses_second")
    const outsider = Session.ID.make("ses_outsider")
    const send = (input: Partial<Parameters<AgentMailbox.Mailbox["send"]>[0]> = {}) =>
      mailbox.send({ from: first, to: second, body: "hello", participants: [first, second], ...input })

    const unknownSender = send({ from: outsider })
    expect(Result.isFailure(unknownSender) && unknownSender.failure).toContain("unknown mailbox sender: ses_outsider")
    const unknownRecipient = send({ to: outsider })
    expect(Result.isFailure(unknownRecipient) && unknownRecipient.failure).toContain(
      "unknown mailbox recipient: ses_outsider",
    )
    const self = send({ to: first })
    expect(Result.isFailure(self) && self.failure).toContain("sender and recipient must differ")
    const tooLongRecipient = send({ to: "x".repeat(AgentMailbox.limits.participantID + 1) })
    expect(Result.isFailure(tooLongRecipient)).toBe(true)
    const tooLongBody = send({ body: "x".repeat(AgentMailbox.limits.body + 1) })
    expect(Result.isFailure(tooLongBody) && tooLongBody.failure).toBe("message body must be 1-4000 characters")
    const exact = new AgentMailbox.Mailbox()
    expect(
      Result.isSuccess(
        exact.send({ from: first, to: second, body: "x".repeat(AgentMailbox.limits.body), participants: [first, second] }),
      ),
    ).toBe(true)
    expect(Result.isSuccess(send())).toBe(true)
    expect(mailbox.unread(second)).toHaveLength(1)
    expect(mailbox.history(second)).toHaveLength(1)
    expect(mailbox.unread(second)).toHaveLength(1)

    const broadcast = send({ to: AgentMailbox.broadcast, body: "everyone" })
    expect(Result.isSuccess(broadcast)).toBe(true)
    expect(mailbox.drain(second).map((message) => message.body)).toEqual(["hello", "everyone"])
    expect(mailbox.unread(first)).toEqual([])

    for (let index = mailbox.size(); index < AgentMailbox.limits.messages; index++) expect(Result.isSuccess(send())).toBe(true)
    const full = send()
    expect(Result.isFailure(full) && full.failure).toContain("mailbox message limit reached")
    expect(mailbox.size()).toBe(AgentMailbox.limits.messages)
  })
})
