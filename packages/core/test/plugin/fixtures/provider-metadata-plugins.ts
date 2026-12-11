import { AssistantMessage, Message, SystemMessage, ToolMessage, UserMessage } from "@opencode/ai/effect"
import { Plugin } from "@opencode/plugin/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Effect } from "effect"

// Context hooks distilled from published plugins that read or write `providerMetadata` on hook messages.
type Messages = Array<SessionRequestMessage>
type Part = SessionRequestMessage["content"][number]
type Metadata = Record<string, Record<string, unknown>>

const record = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {}
const parts = (messages: Messages, change: (part: Part) => Part) =>
  messages.map((message) => ({ ...message, content: message.content.map(change) })) as Messages

export const cases: Record<string, (messages: Messages) => Messages> = {
  // claude-opencode-multiuser and codex-opencode-multiuser (src/index.ts): tag user messages with their ID.
  "multiuser: tags user messages in providerMetadata": (messages) =>
    messages.map((message) =>
      message.role === "user" && message.id
        ? {
            ...message,
            providerMetadata: { ...message.providerMetadata, claudeMultiuser: { messageId: message.id } },
          }
        : message,
    ),
  // opencode-plugboard (src/session/context.ts): appends replayed history with plain signed reasoning parts.
  "plugboard: appends plain reasoning parts with only providerMetadata": (messages) => [
    ...messages,
    {
      role: "assistant",
      content: [
        { type: "reasoning", text: "Replayed", providerMetadata: { anthropic: { signature: "replayed" } } },
        { type: "text", text: "Replayed answer" },
      ],
    } as SessionRequestMessage,
  ],
  // opencode-token-slim (index.ts stripItemId): rewrites a part's providerMetadata without the OpenAI item ID.
  "token-slim: rewrites providerMetadata on a part": (messages) =>
    parts(messages, (part) => {
      const meta = record("providerMetadata" in part ? part.providerMetadata : undefined)
      if (!("openai" in meta)) return part
      const { itemId: _, ...openai } = record(meta.openai)
      return { ...part, providerMetadata: { ...meta, openai } } as Part
    }),
  // opencode-clm (src/opencode-v2.ts): clears metadata on parts it edits.
  "clm: deletes or clears providerMetadata on edited parts": (messages) =>
    parts(messages, (part) => {
      if (part.type === "tool-result")
        return { ...part, result: { type: "text", value: "edited" }, providerMetadata: undefined }
      if (part.type !== "text") return part
      const rebuilt: Part & { providerMetadata?: unknown } = { ...part, text: "edited" }
      delete rebuilt.providerMetadata
      return rebuilt
    }),
  // cursor-opencode-provider (src/opencode2/tool-results.ts): records a status on tool results.
  "cursor: adds a status to tool results' providerMetadata": (messages) =>
    parts(messages, (part) => {
      if (part.type !== "tool-result") return part
      const metadata = record(part.providerMetadata)
      const cursor = record(metadata.cursor)
      return {
        ...part,
        providerMetadata: { ...metadata, cursor: { ...cursor, opencodeToolResult: "failure" } } as Metadata,
      }
    }),
  // opencode-lacuna (src/opencode/server/host.ts): strips echoed tags, then rebuilds each message with its constructor.
  "lacuna: rebuilds messages with their @opencode/ai constructor": (messages) =>
    messages.map((message) => {
      const edited = {
        ...message,
        content: message.content.map((part) =>
          part.type === "text" ? { ...part, text: part.text.replace(/<echo>.*<\/echo>/, "") } : part,
        ),
      }
      const Ctor = { system: SystemMessage, user: UserMessage, assistant: AssistantMessage, tool: ToolMessage }[
        message.role
      ] as unknown as (new (input: unknown) => SessionRequestMessage) | undefined
      return Ctor
        ? new Ctor(edited)
        : (Message.make(edited as Parameters<typeof Message.make>[0]) as SessionRequestMessage)
    }),
  // @cortexkit/opencode-magic-context (src/v2/fold/restore.ts): restores history as plain parts under the old name.
  "magic-context: restores plain parts with only providerMetadata": (messages) =>
    messages.map((message) =>
      message.role === "assistant"
        ? {
            ...message,
            content: message.content.flatMap((part): Array<unknown> => {
              const reuse = part.type === "reasoning"
              if (part.type === "text" || part.type === "reasoning")
                return [
                  { type: part.type, text: part.text, providerMetadata: reuse ? part.providerMetadata : undefined },
                ]
              if (part.type === "tool-call")
                return [
                  {
                    type: "tool-call",
                    id: part.id,
                    name: part.name,
                    input: part.input,
                    providerMetadata: part.providerMetadata,
                  },
                ]
              return [part]
            }),
          }
        : message,
    ) as Messages,
  // leakshield (dist/core/session-guard.js): swaps opaque provider state for sentinels in place.
  "leakshield: swaps provider state for sentinels in place": (messages) => {
    for (const message of messages)
      for (const part of message.content) {
        if (!("providerMetadata" in part)) continue
        for (const metadata of Object.values(record(part.providerMetadata)))
          for (const key of Object.keys(record(metadata))) record(metadata)[key] = `[leakshield:${key}]`
      }
    return messages
  },
}

export default Plugin.define({
  id: "provider-metadata-plugins",
  effect: (ctx) =>
    ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        event.messages = cases[String(ctx.options.case)]!(event.messages)
      }),
    ),
})
