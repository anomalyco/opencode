import { Schema } from "effect"
import { defaultToolResultValue } from "../utils/tool-result.js"
import { CacheHint, JsonSchema } from "./options.js"
import { withStatics } from "./shared.js"

export interface ToolTextContent extends Schema.Schema.Type<typeof ToolTextContent> {}
export const ToolTextContent = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
}).annotate({ identifier: "Tool.TextContent" })

export interface ToolFileContent extends Schema.Schema.Type<typeof ToolFileContent> {}
export const ToolFileContent = Schema.Struct({
  type: Schema.Literal("file"),
  uri: Schema.String,
  mime: Schema.String,
  name: Schema.optional(Schema.String),
}).annotate({ identifier: "Tool.FileContent" })

export const ToolContent = Schema.Union([ToolTextContent, ToolFileContent])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Tool.Content" })
export type ToolContent = Schema.Schema.Type<typeof ToolContent>

const toolResultValueSchema = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("json"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("text"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("error"),
    value: Schema.Unknown,
  }),
  Schema.Struct({
    type: Schema.Literal("content"),
    value: Schema.Array(ToolContent),
  }),
])
  .annotate({ identifier: "AI.ToolResult" })
  .pipe(Schema.toTaggedUnion("type"))
export type ToolResultValue = Schema.Schema.Type<typeof toolResultValueSchema>
const isToolResultValue = Schema.is(toolResultValueSchema)

export const ToolResultValue = withStatics(toolResultValueSchema, {
  make: (value: unknown, type?: ToolResultValue["type"]): ToolResultValue => {
    if (isToolResultValue(value)) return value
    if (type === undefined) return defaultToolResultValue(value)
    if (type === "content") return { type, value: Array.isArray(value) ? value : [] }
    return { type, value }
  },
})

/**
 * Raw-text wire encoding for a tool with exactly one required string parameter, or the one its `field` names among
 * others. Models that accept the format write that parameter's value directly instead of JSON arguments, after a
 * first line holding the others; calls still decode to the normal object input.
 */
export const Freeform = Schema.Union([
  Schema.Struct({ type: Schema.Literal("text"), field: Schema.optionalKey(Schema.String) }),
  Schema.Struct({ type: Schema.Literal("regex"), pattern: Schema.String, field: Schema.optionalKey(Schema.String) }),
  Schema.Struct({ type: Schema.Literal("lark"), grammar: Schema.String, field: Schema.optionalKey(Schema.String) }),
]).annotate({ identifier: "Tool.Freeform" })
export type Freeform = typeof Freeform.Type

const toolDefinitionFields = {
  name: Schema.String,
  description: Schema.String,
  inputSchema: JsonSchema,
  outputSchema: Schema.optional(JsonSchema),
  freeform: Schema.optional(Freeform),
  cache: Schema.optional(CacheHint),
  native: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  /**
   * The tool may answer after the model moves on: a `running` result first, the final one in a later message.
   * Honored only on models with `capabilities.tools.async` whose protocol lowers async tools (OpenAI Responses);
   * elsewhere it is an ordinary tool.
   */
  async: Schema.optional(Schema.Boolean),
}

export type ToolDefinitionInput = Schema.Struct.Type<typeof toolDefinitionFields>

export class ToolDefinition extends Schema.Class<ToolDefinition>("AI.ToolDefinition")({
  type: Schema.Literal("tool"),
  ...toolDefinitionFields,
}) {
  constructor(input: ToolDefinitionInput) {
    super({ ...input, type: "tool" })
  }
}

export namespace ToolDefinition {
  export type Input = ToolDefinition | ToolDefinitionInput

  /** Normalize tool definition input into the canonical `ToolDefinition` class. */
  export const make = (input: Input) => (input instanceof ToolDefinition ? input : new ToolDefinition(input))

  /**
   * The parameter a freeform call fills, when it is a required string: the one the format's `field` names, otherwise
   * the input schema's only property.
   */
  export const freeformField = (schema: JsonSchema, freeform?: Freeform) => {
    const properties = Object.entries(Schema.is(JsonSchema)(schema.properties) ? schema.properties : {})
    if (freeform?.field === undefined && properties.length !== 1) return undefined
    const [name, property] = properties.find(([name]) => (freeform?.field ?? name) === name) ?? []
    if (name === undefined || !Schema.is(JsonSchema)(property) || property.type !== "string") return undefined
    return Array.isArray(schema.required) && schema.required.includes(name) ? name : undefined
  }
}

export type ToolNamespace = {
  readonly type: "namespace"
  readonly name: string
  readonly description?: string
  readonly tools: ReadonlyArray<ToolEntry>
}

export type ToolNamespaceInput = Omit<ToolNamespace, "type" | "tools"> & {
  readonly tools: ReadonlyArray<ToolEntryInput>
}
export type ToolNamespaceEntryInput = ToolNamespaceInput & { readonly type: "namespace" }

export const ToolNamespace: Schema.Codec<ToolNamespace> & {
  readonly make: (input: ToolNamespace | ToolNamespaceInput) => ToolNamespace
} = withStatics(
  Schema.Struct({
    type: Schema.Literal("namespace"),
    name: Schema.String,
    description: Schema.optional(Schema.UndefinedOr(Schema.String)),
    tools: Schema.Array(Schema.suspend((): Schema.Codec<ToolEntry> => ToolEntry)),
  }).annotate({ identifier: "AI.ToolNamespace" }),
  {
    make: (input: ToolNamespace | ToolNamespaceInput): ToolNamespace => ({
      ...input,
      type: "namespace",
      tools: input.tools.map(ToolEntry.make),
    }),
  },
)

export type ToolEntry = ToolDefinition | ToolNamespace
export type ToolEntryInput = ToolDefinition.Input | ToolNamespaceEntryInput
export const ToolEntry: Schema.Codec<ToolEntry> & {
  readonly make: (input: ToolEntryInput) => ToolEntry
} = withStatics(
  Schema.Union([ToolDefinition, ToolNamespace]).pipe(
    Schema.toTaggedUnion("type"),
    Schema.annotate({ identifier: "AI.ToolEntry" }),
  ),
  {
    make: (input: ToolEntryInput): ToolEntry =>
      "type" in input && input.type === "namespace" ? ToolNamespace.make(input) : ToolDefinition.make(input),
  },
)
