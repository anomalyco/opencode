export * as ClaudeSessionHooks from "./session.js"

import { AssistantMessage, ToolMessage } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionRequest, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { Effect, Option, Schema } from "effect"
import { Config } from "../../../config.js"
import { RequestKind } from "./language-model/request-kind.js"
import { ClaudeProvider } from "./provider.js"

// OpenCode records stopped tools (including a plain permission rejection and a location reload) with this error.
const decodeAborted = Schema.decodeUnknownOption(
  Schema.Struct({ error: Schema.Struct({ type: Schema.Literal("aborted"), message: Schema.optional(Schema.String) }) }),
)

// Hooks see provider metadata as `providerMetadata`.
type ToolResultPart = Extract<SessionRequestMessage["content"][number], { readonly type: "tool-result" }>

const flagToolError = (part: ToolResultPart): ToolResultPart => {
  if (part.result.type !== "error") return part
  const aborted = decodeAborted(part.result.value)
  // A location reload continues the turn; interrupting Claude Code would record it as a user rejection.
  const reloaded =
    Option.isSome(aborted) && (aborted.value.error.message?.includes("because the location shut down") ?? false)
  const flags = {
    ...part.providerMetadata?.[ClaudeProvider.ID],
    toolError: true,
    toolAborted: Option.isSome(aborted) && !reloaded,
    ...(reloaded && { toolReloaded: true }),
  }
  return { ...part, providerMetadata: { ...part.providerMetadata, [ClaudeProvider.ID]: flags } }
}

export const register = Effect.fn("ClaudeSessionHooks.register")(function* (ctx: Context) {
  yield* ctx.session.hook(
    "model.request",
    (event) =>
      Effect.gen(function* () {
        event.headers[RequestKind.HEADER] = event.kind
        if (event.kind !== "primary") return
        const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.orDie)
        if (session.fork) event.headers[RequestKind.FORK_HEADER] = session.fork.sessionID
      }),
    { providerID: ClaudeProvider.ID },
  )

  const config = yield* Config.Service
  const omitFallback = (event: SessionRequest) =>
    Effect.gen(function* () {
      // The fallback and an explicit limit can both be 32k. Keep the fitted budget only for configured limits.
      let output = 0
      for (const entry of yield* config.entries()) {
        if (entry.type !== "document") continue
        output = entry.info.providers?.[event.model.providerID]?.models?.[event.model.id]?.limit?.output ?? output
      }
      if (output <= 0) delete event.options.maxTokens
    })
  for (const kind of ["context", "compaction", "generate"] as const)
    yield* ctx.session.hook(kind, omitFallback, { providerID: ClaudeProvider.ID })

  yield* ctx.session.hook(
    "context",
    (event) =>
      Effect.sync(() => {
        // Preserve tool error status before the AI SDK bridge flattens error results to plain text.
        event.messages = event.messages.map((message) => {
          if (message.role === "tool")
            return new ToolMessage({ ...message, content: message.content.map(flagToolError) })
          if (message.role !== "assistant") return message
          const content = message.content.map((part) => (part.type === "tool-result" ? flagToolError(part) : part))
          return new AssistantMessage({ ...message, content })
        })
      }),
    { providerID: ClaudeProvider.ID },
  )
  // Claude Code already retries API failures. Replaying the whole turn here also retries permanent billing errors.
  yield* ctx.session.hook(
    "retry",
    (event) =>
      Effect.sync(() => {
        event.decision = { retry: false }
      }),
    { providerID: ClaudeProvider.ID },
  )
})
