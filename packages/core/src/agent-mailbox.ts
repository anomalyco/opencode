export * as AgentMailbox from "./agent-mailbox.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer, Result } from "effect"
import { SessionSchema } from "./session/schema.js"

export const toolName = "agent_message"
/** Broadcast target: every participant except the sender. */
export const broadcast = "*"
export const kinds = ["note", "question", "reply", "status"] as const
export type Kind = (typeof kinds)[number]

export const limits = {
  participants: 64,
  participantID: 64,
  body: 4_000,
  messages: 1_000,
} as const

export interface Message {
  readonly id: number
  readonly from: SessionSchema.ID
  /** Recipient session ID, or `"*"` for a broadcast. */
  readonly to: string
  readonly body: string
  readonly kind: Kind
}

/**
 * Bounded in-memory mailbox shared by the subagents of one parent session. Participants are not registered on the
 * mailbox: the caller supplies the current roster, so every send is validated against the sessions that exist now.
 * `drain` marks messages read for its recipient; `history` never does.
 */
export class Mailbox {
  readonly #messages: Message[] = []
  readonly #readBy = new Map<number, Set<SessionSchema.ID>>()
  #nextId = 1

  /** Total messages posted so far (direct and broadcast). */
  size(): number {
    return this.#messages.length
  }

  send(input: {
    readonly from: SessionSchema.ID
    readonly to: string
    readonly body: string
    readonly kind?: Kind
    readonly participants: ReadonlyArray<SessionSchema.ID>
  }): Result.Result<Message, string> {
    const from = input.from
    if (!input.participants.includes(from))
      return Result.fail(
        `unknown mailbox sender: ${from} (participants: ${input.participants.join(", ")})`,
      )
    const to = input.to.trim()
    if (!to || to.length > limits.participantID)
      return Result.fail(`recipient must be a participant id or "${broadcast}" for broadcast`)
    if (to !== broadcast && !input.participants.includes(to as SessionSchema.ID))
      return Result.fail(`unknown mailbox recipient: ${to} (participants: ${input.participants.join(", ")})`)
    if (to === from) return Result.fail("sender and recipient must differ (use broadcast to reach everyone)")
    const body = input.body.trim()
    if (!body || body.length > limits.body)
      return Result.fail(`message body must be 1-${limits.body} characters`)
    const kind = input.kind ?? "note"
    if (!(kinds as readonly string[]).includes(kind))
      return Result.fail(`message kind must be one of: ${kinds.join(", ")} (got ${String(kind)})`)
    if (this.#messages.length >= limits.messages)
      return Result.fail(`mailbox message limit reached (max ${limits.messages} per conversation)`)
    const message: Message = { id: this.#nextId, from, to, body, kind }
    this.#nextId += 1
    this.#messages.push(message)
    this.#readBy.set(message.id, new Set())
    return Result.succeed(message)
  }

  /** Messages visible to `recipient` that it has not drained yet. */
  unread(recipient: SessionSchema.ID): readonly Message[] {
    return this.#messages.filter(
      (message) => this.#visibleTo(message, recipient) && !this.#readBy.get(message.id)?.has(recipient),
    )
  }

  /** Unread messages for `recipient`, marked read. This is the `inbox` action. */
  drain(recipient: SessionSchema.ID): readonly Message[] {
    const unread = this.unread(recipient)
    for (const message of unread) this.#readBy.get(message.id)?.add(recipient)
    return unread
  }

  /** Every message visible to `recipient` (its own sent mail included), read or not. */
  history(recipient?: SessionSchema.ID): readonly Message[] {
    if (recipient === undefined) return [...this.#messages]
    return this.#messages.filter((message) => message.from === recipient || this.#visibleTo(message, recipient))
  }

  #visibleTo(message: Message, recipient: SessionSchema.ID): boolean {
    if (message.from === recipient) return false
    return message.to === broadcast || message.to === recipient
  }
}

/** Render messages as stable `#id [kind] from -> to: body` lines for prompts and tool results. */
export const formatMessages = (messages: readonly Message[]) =>
  messages.map((message) => `#${message.id} [${message.kind}] ${message.from} -> ${message.to}: ${message.body}`).join("\n")

export interface Interface {
  readonly get: (scopeID: SessionSchema.ID) => Mailbox | undefined
  readonly mailbox: (scopeID: SessionSchema.ID) => Mailbox
}

export class Service extends Context.Service<Service, Interface>()("@opencode/AgentMailbox") {}

const layer = Layer.sync(Service, () => {
  const mailboxes = new Map<SessionSchema.ID, Mailbox>()
  return Service.of({
    get: (scopeID) => mailboxes.get(scopeID),
    mailbox: (scopeID) => {
      const existing = mailboxes.get(scopeID)
      if (existing !== undefined) return existing
      const created = new Mailbox()
      mailboxes.set(scopeID, created)
      return created
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
