import { AssistantMessage, Message, ReasoningPart, TextPart, ToolMessage, ToolResultPart } from "@opencode/ai/effect"
import { Plugin } from "@opencode/plugin/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Effect } from "effect"

// Context hooks that still use `providerMetadata`, distilled from published plugins.
type Messages = Array<SessionRequestMessage>
type Part = SessionRequestMessage["content"][number]
type Assistant = Extract<SessionRequestMessage, { readonly role: "assistant" }>

const signed = (signature: string) => ({ test: { signature } })
const assistant = (messages: Messages, change: (message: Assistant) => SessionRequestMessage) =>
  messages.map((message) => (message.role === "assistant" ? change(message) : message))
const reasoning = (message: Assistant, change: (part: Extract<Part, { readonly type: "reasoning" }>) => object) =>
  message.content.map((part) => (part.type === "reasoning" ? change(part) : part)) as Assistant["content"]

export const cases: Record<string, (messages: Messages) => Messages> = {
  // opencode-lacuna rebuilds each message with its constructor.
  "edit, then constructor": (messages) =>
    assistant(
      messages,
      (message) =>
        new AssistantMessage({
          ...message,
          content: reasoning(message, (part) => ({ ...part, providerMetadata: signed("edited") })),
        }),
    ),
  // opencode-clm deletes `providerMetadata` from parts it edits.
  "delete, then Message.make": (messages) =>
    assistant(messages, (message) =>
      Message.make({
        ...message,
        content: reasoning(message, (part) => {
          const edited: { providerMetadata?: unknown } = { ...part }
          delete edited.providerMetadata
          return edited
        }),
      }),
    ),
  "parts made with only providerMetadata": (messages) => [
    ...assistant(messages, () =>
      Message.assistant([
        // @ts-expect-error `@opencode/ai` no longer types `providerMetadata`; older plugins still pass it.
        ReasoningPart.make("Think", { providerMetadata: signed("made") }),
        // @ts-expect-error As above.
        TextPart.make("Answer", { providerMetadata: signed("text") }),
      ]),
    ),
    new ToolMessage({
      role: "tool",
      // @ts-expect-error As above.
      content: [ToolResultPart.make({ id: "call_2", name: "bash", result: "ok", providerMetadata: signed("tool") })],
    }),
  ],
  "plain part with only native": (messages) =>
    assistant(messages, (message) => ({
      ...message,
      content: reasoning(message, (part) => ({ type: "reasoning", text: part.text, native: part.native })),
    })),
  // claude/codex-opencode-multiuser tag user messages, opencode-plugboard and @cortexkit/opencode-magic-context replay
  // plain parts with only `providerMetadata`, opencode-clm clears it, and leakshield and cursor-opencode-provider edit
  // it in place or by copy.
  "plain edits": (messages) =>
    messages.map((message) => {
      if (message.role === "user") return { ...message, providerMetadata: { multiuser: { messageId: message.id } } }
      if (message.role === "tool") {
        for (const part of message.content) Object.assign(part.providerMetadata?.test ?? {}, { status: "failure" })
        return message
      }
      if (message.role !== "assistant") return message
      return {
        ...message,
        content: message.content.map((part) =>
          part.type === "reasoning"
            ? { type: "reasoning", text: part.text, providerMetadata: signed("replayed") }
            : { ...part, providerMetadata: undefined },
        ),
      } as SessionRequestMessage
    }),
}

export default Plugin.define({
  id: "provider-metadata",
  effect: (ctx) =>
    ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        event.messages = cases[String(ctx.options.case)]!(event.messages)
      }),
    ),
})
