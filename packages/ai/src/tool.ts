import { Effect, JsonSchema, Schema } from "effect"
import type { Content } from "@opencode/schema/tool"
import type {
  Freeform,
  ToolCallPart,
  ToolDefinition as ToolDefinitionClass,
  ToolOutput as ToolOutputType,
} from "./schema/index.js"
import {
  ToolDefinition,
  ToolEntry,
  ToolFailure,
  ToolOutput,
  type ToolDefinitionInput,
  type ToolEntryInput,
} from "./schema/index.js"
import { isRecord } from "./utils/record.js"

/**
 * Schema constraint for tool input / output values: no decoding or
 * encoding services are allowed. Tools should be self-contained — anything
 * beyond pure data conversion belongs in the handler closure.
 */
export type ToolSchema<T> = Schema.Codec<T, any, never, never>

/** A tool's `input`: an Effect Schema decodes and types it; a raw JSON Schema leaves it `unknown`. */
export type ToolInput = ToolSchema<any> | JsonSchema.JsonSchema

/** The value `execute` receives for a tool `input`. */
export type ToolInputType<Input extends ToolInput> = Input extends ToolSchema<infer T> ? T : unknown

export interface ToolExecuteContext {
  readonly id: ToolCallPart["id"]
  readonly name: ToolCallPart["name"]
  readonly namespace?: ToolCallPart["namespace"]
}

export type ToolExecute<Input extends ToolInput, Success extends ToolSchema<any>> = (
  input: ToolInputType<Input>,
  context?: ToolExecuteContext,
) => Effect.Effect<Schema.Schema.Type<Success>, ToolFailure>

export interface ToolModelOutputInput<Input, Output> {
  readonly id: ToolCallPart["id"]
  readonly input: Input
  readonly output: Output
}

export type ToolToModelOutput<Input extends ToolInput, Success extends ToolSchema<any>> = (
  result: ToolModelOutputInput<ToolInputType<Input>, Success["Encoded"]>,
) => ReadonlyArray<Content>

type FreeformField<T> = {
  [K in keyof T]-?: [Exclude<keyof T, K>] extends [never]
    ? {} extends Pick<T, K>
      ? never
      : T[K] extends string
        ? K
        : never
    : never
}[keyof T]

type RequiredStringField<T> = {
  [K in keyof T]-?: {} extends Pick<T, K> ? never : T[K] extends string ? K : never
}[keyof T]

/**
 * `Freeform` for exactly one required string field or unknown ones (a JSON Schema `input`), `Freeform` naming its
 * `field` for a required string field among others, otherwise `undefined`.
 */
export type FreeformOption<Input extends ToolInput> =
  unknown extends ToolInputType<Input>
    ? Freeform
    : [FreeformField<ToolInputType<Input>>] extends [never]
      ? [RequiredStringField<ToolInputType<Input>>] extends [never]
        ? undefined
        : Freeform & { readonly field: RequiredStringField<ToolInputType<Input>> }
      : Freeform & { readonly field?: FreeformField<ToolInputType<Input>> }

/**
 * A type-safe LLM tool. Each tool bundles its own description, input
 * Schema and output Schema. The execute handler is optional: omit it when you
 * only want to expose a tool schema to the model and handle tool calls outside
 * this package.
 *
 * Errors must be expressed as `ToolFailure`. Unmapped errors and defects fail
 * the stream.
 *
 * A tool holds only its options. Its codecs and `ToolDefinition` are derived
 * once per tool object and cached outside it.
 */
export interface Tool<Input extends ToolInput = any, Success extends ToolSchema<any> = any> {
  /** The tool name the model sees and calls. */
  readonly name: string
  readonly description: string
  readonly input: Input
  readonly output?: Input extends ToolSchema<any> ? Success : JsonSchema.JsonSchema
  readonly execute?: ToolExecute<Input, Success>
  readonly toModelOutput?: ToolToModelOutput<Input, Success>
  readonly freeform?: Freeform
}

/** Tool changes for `Message.tools`: `add` takes what a request's `tools` takes, `remove` the same tools or their names. */
export interface ToolChangesInput {
  readonly add?: ReadonlyArray<Tool | ToolEntryInput>
  readonly remove?: ReadonlyArray<Tool | ToolEntryInput | string>
}

/** A tool with an `execute` handler, which `LLM.loop` and `ToolRuntime.dispatch` can run. */
export type ExecutableTool<Input extends ToolInput = any, Success extends ToolSchema<any> = any> = Tool<
  Input,
  Success
> & {
  readonly execute: ToolExecute<Input, Success>
}

/**
 * Options for `tool`, where `Execute` is the only part that differs between the Effect and Promise clients. Pass an
 * Effect Schema `input` (and optionally an `output` schema that validates the result, otherwise it is sent as is with
 * `undefined` as `null`), or a raw JSON Schema `input` known only at runtime, such as an MCP tool's, with an optional
 * JSON Schema `output`. Omit `execute` to declare a tool the model can call without running it here.
 */
export type ToolOptions<
  Input extends ToolInput,
  Success extends ToolSchema<any>,
  Execute = ToolExecute<Input, Success>,
> = {
  readonly name: string
  readonly description: string
  readonly input: Input
  readonly freeform?: FreeformOption<Input>
  readonly execute?: Execute
  readonly toModelOutput?: ToolToModelOutput<Input, Success>
} & { readonly output?: Input extends ToolSchema<any> ? Success : JsonSchema.JsonSchema }

/**
 * Constructs a tool whose `execute` returns an Effect that fails with `ToolFailure`.
 *
 * ```ts
 * tool({
 *   name: "weather",
 *   description: "Get current weather",
 *   input: Schema.Struct({ city: Schema.String }),
 *   output: Schema.Struct({ temperature: Schema.Number }),
 *   execute: ({ city }) => Effect.succeed({ temperature: 22 }),
 * })
 * ```
 */
export const tool = <
  Input extends ToolInput = typeof Schema.Unknown,
  Success extends ToolSchema<any> = typeof Schema.Unknown,
  Result extends Effect.Effect<Schema.Schema.Type<Success>, ToolFailure> | NoExecute = NoExecute,
>(
  config: ToolOptions<Input, Success, (input: ToolInputType<Input>, context?: ToolExecuteContext) => Result>,
) => build(config, config.execute)

declare const noExecute: unique symbol
/** @internal The inferred `execute` result when `execute` is omitted; no function can return it. */
export type NoExecute = { readonly [noExecute]: never }

/** @internal Builds a tool for both clients from its options and an Effect `execute`. */
export function build<Input extends ToolInput, Success extends ToolSchema<any>, Result>(
  config: ToolOptions<Input, Success, (...args: never) => Result>,
  execute: ((input: ToolInputType<Input>, context?: ToolExecuteContext) => unknown) | undefined,
): 0 extends 1 & Result // `any`
  ? ExecutableTool<Input, Success>
  : [Result, NoExecute] extends [NoExecute, Result]
    ? Tool<Input, Success>
    : ExecutableTool<Input, Success>
export function build(
  config: Omit<ToolOptions<ToolInput, ToolSchema<any>, unknown>, "output"> & {
    readonly output?: ToolSchema<any> | JsonSchema.JsonSchema
  },
  execute: ((input: any, context?: ToolExecuteContext) => any) | undefined,
): Tool {
  const result: Tool = {
    name: config.name,
    description: config.description,
    input: config.input,
    output: config.output,
    execute,
    toModelOutput: config.toModelOutput,
    freeform: config.freeform,
  }
  // Compiling now rejects an invalid `freeform` when the tool is built.
  compiled(result)
  return result
}

/** @internal What a tool's fields compile to. */
export interface CompiledTool {
  readonly decode: (input: unknown) => Effect.Effect<unknown, Schema.SchemaError>
  readonly encode: (value: unknown) => Effect.Effect<unknown, Schema.SchemaError>
  readonly legacyResult: boolean
  readonly definition: ToolDefinitionClass
}

const compiledTools = new WeakMap<Tool, CompiledTool>()

/** @internal A tool's codecs and `ToolDefinition`, derived from its fields once per tool object. */
export const compiled = (tool: Tool): CompiledTool => {
  const cached = compiledTools.get(tool)
  if (cached) return cached
  const next = compile(tool)
  compiledTools.set(tool, next)
  return next
}

/** @internal Whether a request or `Message.tools` entry is a `Tool` rather than a tool definition or namespace. */
export const isTool = (item: Tool | ToolEntryInput): item is Tool => "input" in item

/** @internal The wire entry for a `Tool` or tool entry input. */
export const toEntry = (item: Tool | ToolEntryInput) =>
  isTool(item) ? compiled(item).definition : ToolEntry.make(item)

/** The `ToolDefinition[]` that `LLMRequest.tools` expects, in array order. */
export const toDefinitions = (tools: ReadonlyArray<Tool>): ReadonlyArray<ToolDefinitionClass> =>
  tools.map((item) => compiled(item).definition)

/** @internal The `ToolOutput` for a tool's encoded result: `toModelOutput`'s content, or a string result as text. */
export const project = (tool: Tool, input: unknown, id: ToolCallPart["id"], output: unknown): ToolOutputType =>
  ToolOutput.make(
    output,
    tool.toModelOutput?.({ id, input, output }) ?? (typeof output === "string" ? [{ type: "text", text: output }] : []),
  )

const compile = (tool: Tool): CompiledTool => {
  const input: ToolInput = tool.input
  const output: ToolSchema<any> | JsonSchema.JsonSchema | undefined = tool.output
  const outputSchema = Schema.isSchema(output) ? toJsonSchema(output) : output
  if (!Schema.isSchema(input))
    return {
      decode: Effect.succeed,
      encode: Effect.succeed,
      legacyResult: tool.toModelOutput === undefined,
      definition: definition({
        name: tool.name,
        description: tool.description,
        inputSchema: input,
        outputSchema,
        freeform: tool.freeform,
      }),
    }
  return {
    decode: Schema.decodeUnknownEffect(input),
    encode: Schema.isSchema(output) ? Schema.encodeEffect(output) : (value) => Effect.succeed(value ?? null),
    legacyResult: false,
    definition: definition({
      name: tool.name,
      description: tool.description,
      inputSchema: emptyInputJsonSchema(input) ?? toJsonSchema(input),
      outputSchema,
      freeform: tool.freeform,
    }),
  }
}

/**
 * Describes a no-argument Effect tool input as an empty object, or returns
 * `undefined` when the input takes arguments.
 *
 * Effect emits `{ not: { type: "null" } }` only for an encoded struct with no
 * properties or index signatures, but providers require tool parameters to
 * describe an object. Annotations are kept; any other keyword, such as a
 * check's `minProperties`, leaves the schema as Effect emitted it.
 */
export const emptyInputJsonSchema = (schema: Schema.Top): JsonSchema.JsonSchema | undefined => {
  const { not, ...rest } = Schema.toJsonSchemaDocument(schema, { referencePolicy: () => undefined }).schema
  if (!isRecord(not) || not.type !== "null" || Object.keys(not).length !== 1) return undefined
  if (!Object.keys(rest).every((key) => annotationKeywords.has(key))) return undefined
  return { ...rest, type: "object", properties: {}, additionalProperties: false }
}

const definition = (input: ToolDefinitionInput) => {
  if (input.freeform !== undefined && ToolDefinition.freeformField(input.inputSchema, input.freeform) === undefined)
    throw new Error(
      input.freeform.field === undefined
        ? "A freeform tool needs exactly one parameter, a required string"
        : `A freeform tool's \`${input.freeform.field}\` parameter must be a required string`,
    )
  return new ToolDefinition(input)
}

const annotationKeywords = new Set(["title", "description", "default", "examples", "readOnly", "writeOnly"])

const toJsonSchema = (schema: Schema.Top): JsonSchema.JsonSchema => {
  const document = Schema.toJsonSchemaDocument(schema, { onExcessProperty: "error" })
  if (Object.keys(document.definitions).length === 0) return document.schema
  return { ...document.schema, $defs: document.definitions }
}

export { ToolFailure }
