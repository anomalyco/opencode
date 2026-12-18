export * as ClaudeInstructions from "./instructions.js"

import type { SystemPart } from "@opencode/ai/effect"
import { searchSignature, toolExpression } from "@opencode/codemode"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schema } from "effect"
import { ReadTool } from "../../../tool/plugin/read.js"
import { ClaudeSystemPrompt } from "./language-model/system-prompt.js"
import { ClaudeProvider } from "./provider.js"
import { ToolNames } from "./tools/names.js"

const KINDS = ["context", "generate", "compaction"] as const

const InstructionsMetadata = Schema.Struct({
  experimental: Schema.Struct({
    instructions: Schema.Array(Schema.Struct({ key: Schema.String, text: Schema.String })),
  }),
})

// Claude Code writes its own date and environment, so OpenCode's would repeat them.
const SUPPLIED_BY_CLAUDE = new Set(["core/date", "core/environment"])

export const register = Effect.fn("ClaudeInstructions.register")(function* (ctx: Context) {
  yield* Effect.forEach(
    KINDS,
    (kind) =>
      ctx.session.hook(
        kind,
        (event) =>
          Effect.gen(function* () {
            const agent = yield* ctx.agent.get({ agentID: event.agent }).pipe(Effect.orDie)
            // Read the role from the resolved agent, not by guessing which prompt text is a built-in.
            event.options[ClaudeSystemPrompt.AGENT_OPTION] = agent.data.system ?? ""
            event.options[ClaudeSystemPrompt.INSTRUCTIONS_OPTION] = instructions(event.system, Object.keys(event.tools))
          }),
        { providerID: ClaudeProvider.ID },
      ),
    { discard: true },
  )
})

// The first part is OpenCode's own prompt, which Claude Code's prompt replaces.
function instructions(system: ReadonlyArray<SystemPart>, tools: string[]) {
  const texts: string[] = []
  let catalog: string | undefined
  for (const part of system.slice(1)) {
    const metadata = Schema.decodeUnknownOption(InstructionsMetadata)(part.metadata)
    if (Option.isNone(metadata)) {
      texts.push(part.text)
      continue
    }
    for (const source of metadata.value.experimental.instructions) {
      if (SUPPLIED_BY_CLAUDE.has(source.key)) continue
      if (source.key === "core/codemode") catalog = source.text
      texts.push(source.text)
    }
  }
  if (tools.length > 0) {
    texts.push(
      `When calling a tool directly, use its exact name from the tool list, including the \`${ToolNames.PREFIX}\` prefix. Tool names in instructions and conversation history may be abbreviated.`,
    )
  }
  // An empty catalog still offers execute, but omits search and asks Claude to wait for tools.
  if (tools.includes("execute") && catalog?.includes(searchSignature)) {
    const execute = ToolNames.PREFIX + "execute"
    const read = toolExpression(ReadTool.name)
    const code = catalog.includes(`\n- ${read}(`)
      ? `return await ${read}({path: 'README.md'})`
      : "return search('issues')"
    texts.push(
      `Tools in the Code Mode catalog are JavaScript functions. Call them only inside \`${execute}\`, using their exact JavaScript paths without the MCP prefix.`,
      `For example, call \`${execute}\` with \`${JSON.stringify({ code })}\`.`,
    )
  }
  return texts.join("\n\n")
}
