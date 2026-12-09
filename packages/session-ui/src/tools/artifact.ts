import { Effect, Option, Schema } from "effect"
import type { ToolProps } from "./tool-renderer"

/** An artifact a call published, as the artifact tools record it in the call's metadata (`artifact`). */
const Artifact = Schema.Struct({
  id: Schema.String,
  title: Schema.String,
  url: Schema.String,
  provider: Schema.String,
  // A value from a newer server decodes as unknown rather than hiding the card.
  visibility: Schema.optionalKey(
    Schema.Literals(["local", "private", "public"]).pipe(Schema.catchDecoding(() => Effect.succeedNone)),
  ),
})

export type ToolArtifact = typeof Artifact.Type

const decodeCall = Schema.decodeUnknownOption(Schema.Struct({ artifact: Artifact }))

const decodeScriptCalls = Schema.decodeUnknownOption(Schema.Struct({ toolCalls: Schema.Array(Schema.Unknown) }))

const decodeScriptCall = Schema.decodeUnknownOption(
  Schema.Struct({ status: Schema.Literal("completed"), artifact: Artifact }),
)

/**
 * The artifacts a tool part shows as cards: the one a finished call published, or those a Code Mode script's calls
 * published, each once at its latest, in the order they were first published.
 */
export function toolArtifacts(tool: Pick<ToolProps, "tool" | "status" | "metadata">) {
  if (tool.tool !== "execute")
    return tool.status === "completed"
      ? Option.toArray(Option.map(decodeCall(tool.metadata), (call) => call.artifact))
      : []

  const rows = Option.getOrUndefined(decodeScriptCalls(tool.metadata))?.toolCalls ?? []
  const artifacts = rows.flatMap((row) => Option.toArray(Option.map(decodeScriptCall(row), (call) => call.artifact)))

  return [...new Map(artifacts.map((artifact) => [artifact.id, artifact])).values()]
}
