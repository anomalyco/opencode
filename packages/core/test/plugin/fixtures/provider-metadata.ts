import { AssistantMessage, Message, ReasoningPart, TextPart, ToolMessage, ToolResultPart } from "@opencode/ai/effect"
import { Plugin } from "@opencode/plugin/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Effect } from "effect"

// A plugin that still uses `providerMetadata` with `@opencode/ai` constructors, the way plugins written before the
// rename to `native` do. Each case edits the context hook's messages one way.
type Messages = Array<SessionRequestMessage>
type Part = SessionRequestMessage["content"][number]
type Assistant = Extract<SessionRequestMessage, { readonly role: "assistant" }>

const signed = (signature: string) => ({ test: { signature } })
const edit = (messages: Messages, change: (part: Part) => Part) =>
  messages.map((message) =>
    message.role === "assistant" ? { ...message, content: message.content.map(change) } : message,
  ) as Messages
const rebuild = (messages: Messages, make: (message: Assistant) => SessionRequestMessage) =>
  messages.map((message) => (message.role === "assistant" ? make(message) : message))
const reasoning = (change: (part: Extract<Part, { readonly type: "reasoning" }>) => object) => (part: Part) =>
  (part.type === "reasoning" ? change(part) : part) as Part

export const cases: Record<string, (messages: Messages) => Messages> = {
  "edits providerMetadata, then new AssistantMessage": (messages) =>
    rebuild(
      edit(
        messages,
        reasoning((part) => ({ ...part, providerMetadata: signed("edited") })),
      ),
      (message) => new AssistantMessage({ ...message, content: [...message.content] }),
    ),
  "edits providerMetadata, then Message.make": (messages) =>
    rebuild(
      edit(
        messages,
        reasoning((part) => ({ ...part, providerMetadata: signed("edited") })),
      ),
      (message) => Message.make({ ...message, content: [...message.content] }),
    ),
  "deletes providerMetadata, then new AssistantMessage": (messages) => {
    for (const message of messages)
      for (const part of message.content) delete (part as { providerMetadata?: unknown }).providerMetadata
    return rebuild(messages, (message) => new AssistantMessage({ ...message, content: [...message.content] }))
  },
  "drops providerMetadata by destructuring, then Message.make": (messages) =>
    rebuild(
      edit(
        messages,
        reasoning(({ providerMetadata: _, ...part }) => part),
      ),
      (message) => Message.make({ ...message, content: [...message.content] }),
    ),
  "spreads parts into new AssistantMessage": (messages) =>
    rebuild(
      messages,
      (message) => new AssistantMessage({ ...message, content: message.content.map((part) => ({ ...part })) }),
    ),
  "makes parts with providerMetadata in new AssistantMessage": (messages) =>
    rebuild(
      messages,
      (message) =>
        new AssistantMessage({
          ...message,
          content: [
            // @ts-expect-error `@opencode/ai` no longer types `providerMetadata`; older plugins still pass it.
            ReasoningPart.make("Think", { providerMetadata: signed("made") }),
            // @ts-expect-error As above.
            TextPart.make("Answer", { providerMetadata: signed("text") }),
          ],
        }),
    ),
  "makes parts with providerMetadata in Message.assistant": (messages) =>
    rebuild(messages, () =>
      Message.assistant([
        // @ts-expect-error As above.
        ReasoningPart.make("Think", { providerMetadata: signed("made") }),
        // @ts-expect-error As above.
        TextPart.make("Answer", { providerMetadata: signed("text") }),
      ]),
    ),
  "makes a tool result with providerMetadata in new ToolMessage": (messages) => [
    ...messages,
    new ToolMessage({
      role: "tool",
      // @ts-expect-error As above.
      content: [ToolResultPart.make({ id: "call_1", name: "bash", result: "ok", providerMetadata: signed("tool") })],
    }),
  ],
  "builds a plain part with only native": (messages) =>
    edit(
      messages,
      reasoning((part) => ({ type: "reasoning", text: part.text, native: part.native })),
    ),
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
