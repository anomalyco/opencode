import { Effect, Schema } from "effect"
import { Protocol } from "../route/protocol.js"
import type { LLMRequest } from "../schema/index.js"
import { AnthropicMessages } from "./anthropic-messages.js"
import { MetaResponses } from "./meta-responses.js"
import { ProviderShared } from "./shared.js"

const NativeTool = Schema.Union([MetaResponses.WebSearch, MetaResponses.CodeInterpreter])

const fromRequest = Effect.fn("MetaMessages.fromRequest")(function* (
  request: LLMRequest,
  base: typeof AnthropicMessages.protocol.body.from,
) {
  const body = yield* base(request)
  const definitions = ProviderShared.flattenTools(request.tools)
  let container: string | undefined
  const tools =
    body.tools === undefined
      ? undefined
      : yield* Effect.forEach(body.tools, (tool, index) =>
          Effect.gen(function* () {
            const native = definitions[index]?.native
            if (native === undefined) return tool
            const parsed = yield* ProviderShared.validateWith(Schema.decodeUnknownEffect(NativeTool))(native.meta)
            if (parsed.type === "code_interpreter") {
              if (typeof parsed.container === "string") container = parsed.container
              if (typeof parsed.container === "object" && parsed.container.file_ids !== undefined)
                return yield* ProviderShared.invalidRequest("Meta Messages does not support container fileIds")
              return { type: "code_execution_20250522" as const, name: "code_execution" as const }
            }
            if (parsed.search_context_size !== undefined)
              return yield* ProviderShared.invalidRequest("Meta Messages does not support searchContextSize")
            return { type: "web_search" as const, name: "web_search" as const, user_location: parsed.user_location }
          }),
        )
  return {
    ...body,
    ...(container === undefined ? {} : { container }),
    messages: body.messages.map((message) => {
      if (message.role !== "user") return message
      const videos: Array<(typeof message.content)[number]> = []
      const content = message.content.map((block) => {
        if (block.type !== "tool_result" || typeof block.content === "string") return block
        videos.push(...block.content.filter((item) => item.type === "video"))
        return { ...block, content: block.content.filter((item) => item.type !== "video") }
      })
      return videos.length === 0 ? message : { ...message, content: [...content, ...videos] }
    }),
    tools,
  }
})

export const protocol = Protocol.extend(AnthropicMessages.protocol, {
  id: "meta-messages",
  from: fromRequest,
})

/** Anthropic Messages with Meta's hosted tools. */
export const api = AnthropicMessages.compatibleApi({ protocol, headers: undefined })

export * as MetaMessages from "./meta-messages.js"
