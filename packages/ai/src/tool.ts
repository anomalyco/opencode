import { Effect, Schema, SchemaIssue } from "effect"
import type { Content } from "@opencode/schema/tool"
import type { StandardJSONSchemaV1, StandardSchemaV1 } from "@standard-schema/spec"
import { ToolFailure } from "./schema/errors.js"
import type { ToolCallPart } from "./schema/messages.js"
import type { JsonSchema } from "./schema/options.js"
import {
  ToolDefinition,
  ToolEntry,
  type Freeform,
  type ToolResultValue,
  type ToolDefinitionInput,
  type ToolEntryInput,
} from "./schema/tools.js"
import { isRecord } from "./utils/record.js"
import { defaultToolResultValue } from "./utils/tool-result.js"

/**
 * Schema constraint for tool input / output values: no decoding or encoding services are allowed. Matches Effect's
 * `Schema.Codec<T, E, never, never>` structurally without referencing the `effect` package in Promise declarations.
 */
export interface ToolSchema<out T, out E = unknown> {
  readonly Type: T
  readonly Encoded: E
  readonly DecodingServices: never
  readonly EncodingServices: never
  readonly ast: object
}

/**
 * A tool's `input`: an Effect Schema or a [Standard Schema](https://standardschema.dev) (Zod, Valibot, ArkType, ...)
 * decodes and types it; a raw JSON Schema leaves it `unknown`.
 */
export type ToolInput = ToolSchema<unknown> | StandardSchemaV1 | JsonSchema

/** A tool's `output` schema next to a typed `input`: an Effect Schema or a Standard Schema. */
export type ToolOutputSchema = ToolSchema<unknown> | StandardSchemaV1

/** The value `execute` receives for a tool `input`. */
export type ToolInputType<Input extends ToolInput> =
  Input extends ToolSchema<infer T> ? T : Input extends StandardSchemaV1 ? StandardSchemaV1.InferOutput<Input> : unknown

/** The value `execute` returns for a tool `output`. */
export type ToolOutputValue<Output extends ToolOutputSchema> =
  Output extends ToolSchema<infer T> ? T : Output extends StandardSchemaV1 ? StandardSchemaV1.InferInput<Output> : never

/** The encoded or validated `output` value the model and `toModelOutput` see. */
export type ToolOutputEncoded<Output extends ToolOutputSchema> =
  Output extends ToolSchema<unknown>
    ? Output["Encoded"]
    : Output extends StandardSchemaV1
      ? StandardSchemaV1.InferOutput<Output>
      : never

export interface ToolExecuteContext {
  readonly id: ToolCallPart["id"]
  readonly name: ToolCallPart["name"]
  readonly namespace?: ToolCallPart["namespace"]
}

export type ToolExecute<Input extends ToolInput, Success extends ToolOutputSchema> = (
  input: ToolInputType<Input>,
  context: ToolExecuteContext,
) => Effect.Effect<ToolOutputValue<Success>, ToolFailure>

/** What `execute` does in a `tool` from `@opencode/ai`: returns a value or a Promise, and throws to fail. */
export type PromiseToolExecute<Input extends ToolInput, Success extends ToolOutputSchema> = (
  input: ToolInputType<Input>,
  context: ToolExecuteContext & { readonly signal: AbortSignal },
) => ToolOutputValue<Success> | PromiseLike<ToolOutputValue<Success>>

export interface ToolModelOutputInput<Input, Output> {
  readonly id: ToolCallPart["id"]
  readonly input: Input
  readonly output: Output
}

export type ToolToModelOutput<Input extends ToolInput, Success extends ToolOutputSchema> = (
  result: ToolModelOutputInput<ToolInputType<Input>, ToolOutputEncoded<Success>>,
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
export interface Tool<
  Input extends ToolInput = any, // so a `Tool[]` holds tools of any schemas; `execute` is contravariant in its input
  Success extends ToolOutputSchema = any,
  Name extends string = string,
  Execute = ToolExecute<Input, Success>,
> {
  /** The tool name the model sees and calls. */
  readonly name: Name
  readonly description: string
  readonly input: Input
  readonly output?: Input extends ToolOutputSchema ? Success : JsonSchema
  readonly execute?: Execute
  readonly toModelOutput?: ToolToModelOutput<Input, Success>
  readonly freeform?: Freeform
  /** See `ToolDefinition.async`. */
  readonly async?: boolean
}

/** A tool from `@opencode/ai`: its `execute` returns a value or a Promise. */
export type PromiseTool<
  Input extends ToolInput = any, // as in `Tool`
  Success extends ToolOutputSchema = any,
  Name extends string = string,
> = Tool<Input, Success, Name, PromiseToolExecute<Input, Success>>

/** @internal A tool from either entry point, as requests and `Message.tools` take it. */
export type AnyTool = Tool | PromiseTool

interface ToolChangesOf<T> {
  readonly add?: ReadonlyArray<T | ToolEntryInput>
  readonly remove?: ReadonlyArray<T | ToolEntryInput | string>
}

/** Tool changes for `Message.tools`: `add` takes what a request's `tools` takes, `remove` the same tools or their names. */
export interface ToolChangesInput extends ToolChangesOf<AnyTool> {}

/** Tool changes for `Message.tools` in the Promise API: Promise tools and wire entries only. */
export interface PromiseToolChangesInput extends ToolChangesOf<PromiseTool> {}

/** A tool with an `execute` handler, which `ai.loop` and `ToolRuntime.dispatch` can run. */
export type ExecutableTool<
  Input extends ToolInput = any, // as in `Tool`
  Success extends ToolOutputSchema = any,
  Name extends string = string,
  Execute = ToolExecute<Input, Success>,
> = Tool<Input, Success, Name, Execute> & {
  readonly execute: Execute
}

/** A tool from `@opencode/ai` with an `execute` handler. */
export type PromiseExecutableTool<
  Input extends ToolInput = any, // as in `Tool`
  Success extends ToolOutputSchema = any,
  Name extends string = string,
> = ExecutableTool<Input, Success, Name, PromiseToolExecute<Input, Success>>

/**
 * Options for `tool`, where `Execute` is the only part that differs between the Effect and Promise clients. Pass an
 * Effect Schema or Standard Schema `input` (and optionally an `output` schema of either kind that validates the result,
 * otherwise it is sent as is with `undefined` as `null`), or a raw JSON Schema `input` known only at runtime, such as
 * an MCP tool's, with an optional JSON Schema `output`. A Standard Schema must also implement
 * [Standard JSON Schema](https://standardschema.dev/json-schema) so the tool can describe it to the model. Omit
 * `execute` to declare a tool the model can call without running it here.
 */
export type ToolOptions<
  Input extends ToolInput,
  Success extends ToolOutputSchema,
  Execute = ToolExecute<Input, Success>,
  Name extends string = string,
> = {
  readonly name: Name
  readonly description: string
  readonly input: Input
  readonly freeform?: FreeformOption<Input>
  /** See `ToolDefinition.async`. `ai.loop` runs it like any tool and sends its final result. */
  readonly async?: boolean
  readonly execute?: Execute
  readonly toModelOutput?: ToolToModelOutput<Input, Success>
} & { readonly output?: Input extends ToolOutputSchema ? Success : JsonSchema }

/** Options for `tool` from `@opencode/ai`, whose `execute` returns a value or a Promise. */
export type PromiseToolOptions<
  Input extends ToolInput,
  Success extends ToolOutputSchema,
  Name extends string = string,
> = ToolOptions<Input, Success, PromiseToolExecute<Input, Success>, Name>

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
  Success extends ToolOutputSchema = typeof Schema.Unknown,
  Result extends Effect.Effect<ToolOutputValue<Success>, ToolFailure> | NoExecute = NoExecute,
  const Name extends string = string,
>(
  config: ToolOptions<Input, Success, (input: ToolInputType<Input>, context?: ToolExecuteContext) => Result, Name>,
) => build(config, config.execute)

declare const noExecute: unique symbol
/** @internal The inferred `execute` result when `execute` is omitted; no function can return it. */
export type NoExecute = { readonly [noExecute]: never }

/**
 * @internal Builds a tool for both clients from its options and the Effect `execute` the runtime calls. The tool keeps
 * the options' own `execute`, which is typed `Execute`.
 */
export function build<
  Input extends ToolInput,
  Success extends ToolOutputSchema,
  Result,
  Name extends string,
  Execute = ToolExecute<Input, Success>,
>(
  config: ToolOptions<Input, Success, (...args: never) => Result, Name>,
  execute: ((input: ToolInputType<Input>, context: ToolExecuteContext) => unknown) | undefined,
): 0 extends 1 & Result // `any`
  ? ExecutableTool<Input, Success, Name, Execute>
  : [Result, NoExecute] extends [NoExecute, Result]
    ? Tool<Input, Success, Name, Execute>
    : ExecutableTool<Input, Success, Name, Execute>
export function build(
  config: Omit<ToolOptions<ToolInput, ToolOutputSchema, (...args: never) => unknown>, "output"> & {
    readonly output?: ToolOutputSchema | JsonSchema
  },
  execute: ((input: unknown, context: ToolExecuteContext) => any) | undefined, // each overload types `execute`
): Tool<any, any, string, unknown> {
  const result: Tool<any, any, string, unknown> = {
    name: config.name,
    description: config.description,
    input: config.input,
    output: config.output,
    execute: config.execute,
    toModelOutput: config.toModelOutput,
    freeform: config.freeform,
    async: config.async,
  }
  if (config.execute !== undefined && execute !== undefined && execute !== config.execute)
    executors.set(config.execute, execute)
  // Compiling now rejects an invalid `freeform` or a schema without JSON Schema when the tool is built.
  compiled(result)
  return result
}

// Keyed by the tool's own `execute`, so a spread copy of a Promise tool still runs.
const executors = new WeakMap<(...args: never) => unknown, ToolExecute<any, any>>()

/** @internal The Effect `execute` the runtime calls for a tool: its own, or the one `build` made from it. */
export const executeOf = (tool: AnyTool): ToolExecute<any, any> | undefined =>
  tool.execute && (executors.get(tool.execute) ?? (tool.execute as ToolExecute<any, any>))

/** @internal What a tool's fields compile to. */
export interface CompiledTool {
  readonly decode: (input: unknown) => Effect.Effect<unknown, Schema.SchemaError>
  readonly encode: (value: unknown) => Effect.Effect<unknown, Schema.SchemaError>
  readonly legacyResult: boolean
  readonly definition: ToolDefinition
}

const compiledTools = new WeakMap<Omit<Tool, "execute">, CompiledTool>()

/** @internal A tool's codecs and `ToolDefinition`, derived from its fields once per tool object. */
export const compiled = (tool: Omit<Tool, "execute">): CompiledTool => {
  const cached = compiledTools.get(tool)
  if (cached) return cached
  const next = compile(tool)
  compiledTools.set(tool, next)
  return next
}

/** @internal Whether a request or `Message.tools` entry is a `Tool` rather than a tool definition or namespace. */
export const isTool = (item: AnyTool | ToolEntryInput): item is AnyTool => "input" in item

/** @internal The wire entry for a `Tool` or tool entry input. */
export const toEntry = (item: AnyTool | ToolEntryInput) =>
  isTool(item) ? compiled(item).definition : ToolEntry.make(item)

/** @internal The `ToolDefinition[]` for `tools`, in array order. Public callers pass `Tool` values to `ai.request`. */
export const toDefinitions = (tools: ReadonlyArray<AnyTool>): ReadonlyArray<ToolDefinition> =>
  tools.map((item) => compiled(item).definition)

/** @internal The result for a tool's encoded output: `toModelOutput`'s content, a string result as text, or JSON. */
export const project = (tool: AnyTool, input: unknown, id: ToolCallPart["id"], output: unknown): ToolResultValue => {
  const content = tool.toModelOutput?.({ id, input, output })
  if (content === undefined) return defaultToolResultValue(output)
  if (content.length === 1 && content[0]?.type === "text") return { type: "text", value: content[0].text }
  return { type: "content", value: content }
}

/** @internal Compiles an Effect Schema, Standard Schema, or raw JSON Schema into its JSON Schema and decoder. */
export const compileSchema = (
  schema: ToolInput,
  subject = "Output",
): {
  readonly jsonSchema: JsonSchema
  readonly decode: (input: unknown) => Effect.Effect<unknown, Schema.SchemaError>
} => {
  if (Schema.isSchema(schema))
    return {
      jsonSchema: emptyInputJsonSchema(schema) ?? toJsonSchema(schema),
      decode: Schema.decodeUnknownEffect(schema as Schema.Codec<unknown, unknown, never, never>),
    }
  if (isStandardSchema(schema))
    return {
      jsonSchema: standardJsonSchema(subject, "input", schema),
      decode: validate(schema),
    }
  return {
    jsonSchema: schema as JsonSchema,
    decode: Effect.succeed,
  }
}

const compile = (tool: Omit<Tool, "execute">): CompiledTool => {
  const input: ToolInput = tool.input
  const output: ToolOutputSchema | JsonSchema | undefined = tool.output
  const outputSchema: JsonSchema | undefined = Schema.isSchema(output)
    ? toJsonSchema(output)
    : isStandardSchema(output)
      ? standardJsonSchema(`Tool \`${tool.name}\`'s`, "output", output)
      : (output as JsonSchema | undefined)
  if (!Schema.isSchema(input) && !isStandardSchema(input))
    return {
      decode: Effect.succeed,
      encode: Effect.succeed,
      legacyResult: tool.toModelOutput === undefined,
      definition: definition({
        name: tool.name,
        description: tool.description,
        inputSchema: input as JsonSchema,
        outputSchema,
        freeform: tool.freeform,
        async: tool.async,
      }),
    }
  const compiledInput = compileSchema(input, `Tool \`${tool.name}\`'s`)
  return {
    decode: compiledInput.decode,
    encode: Schema.isSchema(output)
      ? Schema.encodeEffect(output as Schema.Codec<unknown, unknown, never, never>)
      : isStandardSchema(output)
        ? validate(output)
        : (value) => Effect.succeed(value ?? null),
    legacyResult: false,
    definition: definition({
      name: tool.name,
      description: tool.description,
      inputSchema: compiledInput.jsonSchema,
      outputSchema,
      freeform: tool.freeform,
      async: tool.async,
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
const emptyInputJsonSchema = (schema: Schema.Top): JsonSchema | undefined => {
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

const toJsonSchema = (schema: Schema.Top): JsonSchema => {
  const document = Schema.toJsonSchemaDocument(schema, { onExcessProperty: "error" })
  if (Object.keys(document.definitions).length === 0) return document.schema
  return { ...document.schema, $defs: document.definitions }
}

const isStandardSchema = (value: unknown): value is StandardSchemaV1 =>
  (typeof value === "object" || typeof value === "function") && value !== null && "~standard" in value

/**
 * Validates with a Standard Schema, failing with the same `SchemaError` an Effect Schema decode does, also when the
 * schema's own validation throws or rejects.
 */
const validate =
  (schema: StandardSchemaV1) =>
  (value: unknown): Effect.Effect<unknown, Schema.SchemaError> =>
    Effect.try({ try: () => schema["~standard"].validate(value), catch: thrownError }).pipe(
      Effect.flatMap((result) =>
        result instanceof Promise
          ? Effect.tryPromise({ try: () => result, catch: thrownError })
          : Effect.succeed(result),
      ),
      Effect.flatMap((result) =>
        result.issues === undefined
          ? Effect.succeed(result.value)
          : Effect.fail(
              new Schema.SchemaError(new SchemaIssue.Composite(Schema.Unknown.ast, toIssues(result.issues), value)),
            ),
      ),
    )

const thrownError = (error: unknown) =>
  new Schema.SchemaError(
    new SchemaIssue.InvalidValue({ message: error instanceof Error ? error.message : String(error) }),
  )

const toIssues = (issues: ReadonlyArray<StandardSchemaV1.Issue>) => {
  const [first = new SchemaIssue.InvalidValue({ message: "Invalid value" }), ...rest] = issues.map(toIssue)
  return [first, ...rest] as const
}

const toIssue = (issue: StandardSchemaV1.Issue) => {
  const leaf = new SchemaIssue.InvalidValue({ message: issue.message })
  if (issue.path === undefined || issue.path.length === 0) return leaf
  return new SchemaIssue.Pointer(
    issue.path.map((segment) => (typeof segment === "object" ? segment.key : segment)),
    leaf,
  )
}

const hasJsonSchema = (schema: StandardSchemaV1): schema is StandardSchemaV1 & StandardJSONSchemaV1 =>
  "jsonSchema" in schema["~standard"]

const standardJsonSchema = (
  subject: string,
  direction: "input" | "output",
  schema: StandardSchemaV1,
): JsonSchema => {
  const label = subject === "Output" ? `Output ${schema["~standard"].vendor}` : `${subject} ${schema["~standard"].vendor} ${direction}`
  if (!hasJsonSchema(schema))
    throw new Error(
      `${label} schema can't produce JSON Schema. Use a schema that implements Standard JSON Schema (https://standardschema.dev/json-schema), such as a Valibot schema wrapped with \`toStandardJsonSchema\` from @valibot/to-json-schema.`,
    )
  const { $schema, ...rest } = convert(label, direction, schema)
  return rest
}

// Libraries throw for schemas they can't represent, such as a Zod transform, so name the source in the error.
const convert = (label: string, direction: "input" | "output", schema: StandardSchemaV1 & StandardJSONSchemaV1) => {
  try {
    return schema["~standard"].jsonSchema[direction]({ target: "draft-2020-12" })
  } catch (error) {
    throw new Error(
      `${label} schema can't be converted to JSON Schema: ${error instanceof Error ? error.message : String(error)}`,
      { cause: error },
    )
  }
}

export { ToolFailure }
