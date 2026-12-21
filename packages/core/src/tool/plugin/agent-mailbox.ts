export * as AgentMailboxTool from "./agent-mailbox.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { DateTime, Effect, Result, Schema } from "effect"
import { AgentMailbox } from "../../agent-mailbox.js"
import { Flag } from "../../flag.js"
import { Session } from "../../session.js"
import { SessionSchema } from "../../session/schema.js"

const actions = ["send", "inbox", "participants", "history"] as const

const Message = Schema.Struct({
  id: Schema.Number,
  from: SessionSchema.ID,
  to: Schema.String,
  body: Schema.String,
  kind: Schema.Literals(AgentMailbox.kinds),
})

const Participant = Schema.Struct({
  sessionID: SessionSchema.ID,
  role: Schema.Literals(["self", "parent", "sibling", "child"]),
  status: Schema.Literals(["running", "idle"]),
  agent: Schema.optionalKey(Schema.String),
  title: Schema.optionalKey(Schema.String),
})

export const Input = Schema.Struct({
  action: Schema.Literals(actions),
  to: Schema.optionalKey(Schema.String).annotate({
    description: `Recipient session ID, or "${AgentMailbox.broadcast}" to message every other participant.`,
  }),
  body: Schema.optionalKey(Schema.String).annotate({
    description: `Message text, 1-${AgentMailbox.limits.body} characters.`,
  }),
  kind: Schema.optionalKey(Schema.Literals(AgentMailbox.kinds)).annotate({
    description: "Message kind. Defaults to note; use question when you need an answer and reply to answer one.",
  }),
})

export const Output = Schema.Struct({
  action: Schema.Literals(actions),
  sent: Schema.optionalKey(Message),
  messages: Schema.optionalKey(Schema.Array(Message)),
  participants: Schema.optionalKey(Schema.Array(Participant)),
})

export const Plugin = {
  id: "opencode.tool.agent-mailbox",
  effect: Effect.fn("AgentMailboxTool.Plugin")(function* (ctx: Context) {
    if (!(yield* Flag.enabled("agent_mailbox"))) return
    const sessions = yield* Session.Service
    const mailboxes = yield* AgentMailbox.Service

    // A mailbox belongs to one parent session: its root session first, then its direct children in creation order.
    // The roster is capped, but the caller is always listed so a child beyond the cap keeps access to the tool.
    const members = (scopeID: SessionSchema.ID, caller?: SessionSchema.Info) =>
      Effect.gen(function* () {
        const root = yield* sessions.get(scopeID).pipe(Effect.orElseSucceed(() => undefined))
        const children = yield* sessions.list({ parentID: scopeID, order: "asc", limit: AgentMailbox.limits.participants }).pipe(
          Effect.map((result) => result.data),
          Effect.orElseSucceed((): ReadonlyArray<SessionSchema.Info> => []),
        )
        const ordered = [...children].sort(
          (left, right) =>
            DateTime.toEpochMillis(left.time.created) - DateTime.toEpochMillis(right.time.created) ||
            left.id.localeCompare(right.id),
        )
        const seen = new Set<SessionSchema.ID>()
        const roster: SessionSchema.Info[] = []
        for (const session of root === undefined ? ordered : [root, ...ordered]) {
          if (seen.has(session.id) || roster.length >= AgentMailbox.limits.participants) continue
          seen.add(session.id)
          roster.push(session)
        }
        if (caller !== undefined && !seen.has(caller.id)) {
          if (roster.length >= AgentMailbox.limits.participants) {
            const dropped = roster.pop()
            if (dropped !== undefined) seen.delete(dropped.id)
          }
          seen.add(caller.id)
          roster.push(caller)
        }
        return roster
      })

    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name: AgentMailbox.toolName,
          options: { codemode: false },
          description: [
            "Message other subagents working under the same parent session.",
            'Use action "send" with a recipient session ID, or to "*" to message every other participant; "inbox" reads and marks your unread mail; "participants" lists who you can message and whether they are running; "history" re-reads every message you sent or received without marking anything read.',
            "Your sender ID is bound to this session. Delivery is asynchronous: unread mail arrives before the recipient's next step.",
          ].join("\n"),
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const caller = yield* sessions
                .get(context.sessionID)
                .pipe(
                  Effect.mapError(
                    (error) => new ToolFailure({ message: `Session not found: ${context.sessionID}`, error }),
                  ),
                )
              const scopeID = caller.parentID
              if (scopeID === undefined)
                return yield* new ToolFailure({
                  message: `${AgentMailbox.toolName} is only available to subagents working under a parent session.`,
                })
              const roster = yield* members(scopeID, caller)
              const ids = roster.map((member) => member.id)
              if (!ids.includes(caller.id))
                return yield* new ToolFailure({
                  message: `This session is not among the mailbox participants (max ${AgentMailbox.limits.participants}).`,
                })
              const mailbox = mailboxes.mailbox(scopeID)

              if (input.action === "send") {
                const to = (input.to ?? "").trim()
                let participants = ids
                if (
                  to !== "" &&
                  to !== AgentMailbox.broadcast &&
                  to.length <= AgentMailbox.limits.participantID &&
                  !ids.includes(to as SessionSchema.ID)
                ) {
                  // Direct children that fall outside the capped roster are still valid recipients.
                  const recipient = yield* sessions
                    .get(to as SessionSchema.ID)
                    .pipe(Effect.orElseSucceed(() => undefined))
                  if (recipient?.parentID === scopeID) participants = [...ids, recipient.id]
                }
                const sent = mailbox.send({
                  from: caller.id,
                  to,
                  body: input.body ?? "",
                  ...(input.kind === undefined ? {} : { kind: input.kind }),
                  participants,
                })
                if (Result.isFailure(sent))
                  return yield* new ToolFailure({ message: `${AgentMailbox.toolName}: ${sent.failure}` })
                const message = sent.success
                return {
                  output: { action: "send" as const, sent: message },
                  content: `${AgentMailbox.toolName}: sent #${message.id} to ${message.to}`,
                  metadata: { messageID: message.id, from: message.from, to: message.to, kind: message.kind },
                }
              }

              if (input.action === "inbox") {
                const messages = mailbox.drain(caller.id)
                return {
                  output: { action: "inbox" as const, messages },
                  content:
                    messages.length === 0
                      ? `${AgentMailbox.toolName}: no unread messages`
                      : `${AgentMailbox.toolName}: ${messages.length} unread message(s):\n${AgentMailbox.formatMessages(messages)}`,
                  metadata: { count: messages.length },
                }
              }

              if (input.action === "history") {
                const messages = mailbox.history(caller.id)
                return {
                  output: { action: "history" as const, messages },
                  content:
                    messages.length === 0
                      ? `${AgentMailbox.toolName}: no message history yet`
                      : `${AgentMailbox.toolName}: history (${messages.length}):\n${AgentMailbox.formatMessages(messages)}`,
                  metadata: { count: messages.length },
                }
              }

              const active = yield* sessions.active
              const participants = roster.map((member) => ({
                sessionID: member.id,
                role:
                  member.id === caller.id
                    ? ("self" as const)
                    : member.id === scopeID
                      ? ("parent" as const)
                      : ("sibling" as const),
                status: active.has(member.id) ? ("running" as const) : ("idle" as const),
                ...(member.agent === undefined ? {} : { agent: member.agent }),
                ...(member.title === undefined ? {} : { title: member.title }),
              }))
              return {
                output: { action: "participants" as const, participants },
                content: [
                  `${AgentMailbox.toolName}: participants (${participants.length}):`,
                  ...participants.map(
                    (participant) =>
                      `- ${participant.sessionID} (${participant.role}, ${participant.status}, ${participant.agent ?? "default agent"})${participant.title === undefined ? "" : `: ${participant.title}`}`,
                  ),
                ].join("\n"),
                metadata: { count: participants.length },
              }
            }),
        }),
      )
      .pipe(Effect.orDie)

    yield* ctx.session.hook("experimental.step", (event) =>
      Effect.gen(function* () {
        const session = yield* sessions.get(event.sessionID).pipe(Effect.orElseSucceed(() => undefined))
        if (session === undefined) return
        const mailbox = mailboxes.get(session.parentID ?? session.id)
        if (mailbox === undefined) return
        const messages = mailbox.drain(session.id)
        if (messages.length === 0) return
        const lines = [
          `[agent mailbox] You have ${messages.length} unread message(s):`,
          AgentMailbox.formatMessages(messages),
        ]
        // Only subagents have the agent_message tool; the top-level parent cannot reply with it.
        if (session.parentID !== undefined) lines.push(`Reply with the ${AgentMailbox.toolName} tool if a response is needed.`)
        event.messages.push({
          text: lines.join("\n"),
          description: `Agent mailbox (${messages.length} unread)`,
          metadata: { source: "agent_mailbox", messageIDs: messages.map((message) => message.id) },
        })
      }),
    )

    // Top-level sessions have no siblings to message; only subagents see the tool.
    const hide = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        if (event.tools[AgentMailbox.toolName] === undefined) return
        const session = yield* sessions.get(event.sessionID).pipe(Effect.orElseSucceed(() => undefined))
        if (session?.parentID === undefined) delete event.tools[AgentMailbox.toolName]
      })
    yield* ctx.session.hook("context", hide)
    yield* ctx.session.hook("compaction", hide)
    yield* ctx.session.hook("generate", hide)
  }),
}
