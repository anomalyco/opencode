import { ToolFailure, type ToolDefinition } from "@opencode/ai/effect"
import { isRecord } from "@opencode/util/record"
import { Tool } from "@opencode/schema/tool"
import type { StandardJSONSchemaV1, StandardSchemaV1 } from "@standard-schema/spec"
import { Effect, JsonPointer, JsonSchema, Result, Schema, SchemaAST, SchemaIssue, SchemaRepresentation } from "effect"
import { $ZodType, toJSONSchema } from "zod/v4/core"
import { Permission } from "../permission.js"

const formatEffectIssues = SchemaIssue.makeFormatterStandardSchemaV1()

// Codecs for raw JSON Schema inputs (mostly MCP tools), built once per schema object; schemas are not edited after
// registration. Not an Effect `Cache`: each entry keeps its lookup fiber, which keeps the caller's stack frames and
// through them the `Effect.fn` closures over its Location's services, so evicted Locations stayed alive.
const jsonSchemas = new WeakMap<object, Schema.Codec<unknown> | undefined>()

export const codecFor = (schema: JsonSchema.JsonSchema) => {
  if (jsonSchemas.has(schema)) return jsonSchemas.get(schema)
  const codec = Result.try(() => jsonSchema(schema)).pipe(Result.getOrUndefined)
  jsonSchemas.set(schema, codec)
  return codec
}

/**
 * The schema without `description` annotations at any depth, for a tool that reuses a documented API schema but
 * needs a shorter signature. Validation is unchanged.
 */
export const withoutDescriptions = <S extends Schema.Top>(schema: S) =>
  Schema.make<
    Schema.Codec<
      Schema.Schema.Type<S>,
      Schema.Codec.Encoded<S>,
      Schema.Codec.DecodingServices<S>,
      Schema.Codec.EncodingServices<S>
    >
  >(stripDescriptions(schema.ast))

const stripDescriptions = (ast: SchemaAST.AST): SchemaAST.AST => {
  const inner = "recur" in ast && typeof ast.recur === "function" ? ast.recur(stripDescriptions) : ast
  return SchemaAST.resolveDescription(inner) === undefined
    ? inner
    : Schema.make<Schema.Top>(inner).annotate({ description: undefined }).ast
}

const codemodeOverrides = (tool: Tool.Info<any, any>, codemode: boolean) =>
  codemode && typeof tool.options?.codemode === "object" && tool.options.codemode !== null
    ? tool.options.codemode
    : undefined

export const definition = (tool: Tool.Info<any, any>, codemode = false): ToolDefinition => {
  const overrides = codemodeOverrides(tool, codemode)
  const output = overrides?.output ?? tool.output
  return {
    type: "tool",
    name: effectiveName(tool),
    description: overrides?.description ?? tool.description,
    inputSchema: inputJsonSchema(overrides?.input ?? tool.input),
    ...(tool.freeform && { freeform: tool.freeform }),
    ...(output === undefined ? {} : { outputSchema: outputJsonSchema(output) }),
  }
}

/** The input a tool call receives, checked against its direct or Code Mode input schema. */
export const decode = (tool: Tool.Info<any, any>, input: unknown, codemode = false) => {
  const override = codemodeOverrides(tool, codemode)?.input
  // A Code Mode input schema narrows what programs may pass, so it drops fields it does not declare.
  if (override !== undefined) return decodeInput(tool, override, input, codemode)
  return decodeInput(tool, tool.input, input, codemode).pipe(Effect.map((decoded) => withUndeclared(input, decoded)))
}

/** A tool's result checked against its direct or Code Mode output schema, with its content normalized. */
export const settle = (tool: Tool.Info<any, any>, result: Tool.Result, codemode = false) =>
  Effect.gen(function* () {
    const outputSchema = codemodeOverrides(tool, codemode)?.output ?? tool.output
    if (outputSchema === undefined) {
      if ("output" in result)
        return yield* Effect.die(new Error("Tool result declared output without an output schema"))
      return {
        output: undefined,
        content: normalizeContent(result.content),
        ...(result.metadata === undefined ? {} : { metadata: yield* encodeMetadata(result.metadata) }),
      }
    }
    if (!("output" in result)) return yield* new Tool.Error({ message: "Tool did not return its declared output" })
    const output = yield* encodeOutput(outputSchema, result.output)
    return {
      output,
      content: normalizeContent(result.content, output),
      ...(result.metadata === undefined ? {} : { metadata: yield* encodeMetadata(result.metadata) }),
    }
  })

// Normalize once at the plugin boundary. Walking metadata can itself throw (e.g. an accessor), before schema
// validation gets a chance to report it. A bad result fails its call; bad progress or failure metadata is optional.
const decodeMetadata = Schema.decodeUnknownSync(Schema.Record(Schema.String, Schema.Json))

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (!isRecord(value) || Array.isArray(value)) return false
  const prototype = Object.getPrototypeOf(value)
  return prototype === null || prototype === Object.prototype
}

export const jsonMetadata = (metadata: Tool.Metadata) =>
  Result.try(() => {
    if (!isPlainObject(metadata)) throw new TypeError("Non-plain tool metadata")
    return decodeMetadata(withoutUndefined(metadata, new Set()))
  }).pipe(Result.getOrUndefined)

export const encodeMetadata = (metadata: Tool.Metadata) => {
  const value = jsonMetadata(metadata)
  return value === undefined
    ? Effect.fail(new Tool.Error({ message: "Tool returned non-JSON metadata" }))
    : Effect.succeed(value)
}

function withoutUndefined(value: unknown, parents: Set<object>): unknown {
  if (!Array.isArray(value) && !isRecord(value)) return value
  if (!Array.isArray(value) && !isPlainObject(value)) return value
  if (parents.has(value)) throw new TypeError("Cyclic tool metadata")
  parents.add(value)
  const result = Array.isArray(value)
    ? Array.from(value, (item) => withoutUndefined(item ?? null, parents))
    : Object.fromEntries(
        Object.entries(value).flatMap(([key, item]) =>
          item === undefined ? [] : [[key, withoutUndefined(item, parents)]],
        ),
      )
  parents.delete(value)
  return result
}

export const execute = (tool: Tool.Info<any, any>, input: unknown, context: Tool.Context) =>
  Effect.gen(function* () {
    const decoded = yield* decode(tool, input, context.codemode === true)
    // Tool implementations declare `Tool.Error` but plugins can fail with anything at
    // runtime. A foreign typed failure would slip past every `catchTag("Tool.Error")`
    // downstream and leave its call permanently unsettled, so the declared contract is
    // enforced here at the untrusted boundary. Declines tunnel through as defects and
    // interrupts are not errors; neither is touched.
    const result = yield* tool.execute(decoded, context).pipe(Effect.mapError(settleError))
    return yield* settle(tool, result, context.codemode === true)
  })

/** Convert a standalone `ToolFailure` from `@opencode/ai` into a canonical `Tool.Error`, leaving other values alone. */
export const toToolError = <E>(error: E): E | Tool.Error =>
  error instanceof ToolFailure
    ? new Tool.Error({
        message: error.message,
        ...(error.error !== undefined ? { error: error.error } : {}),
        ...(error.metadata !== undefined ? { metadata: error.metadata } : {}),
      })
    : error

export const settleError = (error: unknown): Tool.Error => {
  const current = toToolError(error)
  const settlement = findSettlement(current)
  if (settlement) {
    const message = settlementMessage(settlement)
    if (current instanceof Tool.Error && current.message === message) return current
    return new Tool.Error({
      message,
      error: settlement,
      ...(current instanceof Tool.Error && current.metadata !== undefined ? { metadata: current.metadata } : {}),
    })
  }
  if (current instanceof Tool.Error) return current
  return new Tool.Error({ message: current instanceof globalThis.Error ? current.message : String(current) })
}

// Built-ins attach their permission failure to a curated Tool.Error or ToolFailure. Find the typed settlement through
// those wrappers so the leaf's generic message cannot replace the policy reason or the user's correction.
const findSettlement = (error: unknown): Permission.Error | undefined => {
  if (error instanceof Permission.BlockedError || error instanceof Permission.CorrectedError) return error
  if (error instanceof Tool.Error || error instanceof ToolFailure) return findSettlement(error.error)
}

const settlementMessage = (error: Permission.Error) => {
  switch (error._tag) {
    case "Permission.BlockedError":
      return error.message
    case "Permission.CorrectedError":
      return error.feedback
  }
}

const decodeInput = (
  tool: Pick<Tool.Info, "name" | "options">,
  schema: Tool.ValueSchema<any>,
  value: unknown,
  codemode: boolean,
) =>
  Effect.gen(function* () {
    const result = yield* validateInput(schema, value)
    if (!result.issues) return result.value
    return yield* new Tool.Error({
      message: codemode
        ? yield* formatCodeModeIssues(tool, schema, result.issues, value)
        : formatInputIssues(effectiveName(tool), result.issues, value),
    })
  })

// Decoding drops fields the schema does not declare. The tool gets them back, e.g. an MCP server that accepts a field
// its registered schema predates, while decoded values, defaults and transforms win.
const withUndeclared = (input: unknown, decoded: unknown): unknown => {
  if (Array.isArray(input) && Array.isArray(decoded) && input.length === decoded.length)
    return decoded.map((item, index) => withUndeclared(input[index], item))
  if (!isRecord(input) || !isRecord(decoded) || Object.getPrototypeOf(decoded) !== Object.prototype) return decoded
  return Object.fromEntries([
    ...Object.entries(input),
    ...Object.entries(decoded).map(([key, item]) => [key, withUndeclared(input[key], item)]),
  ])
}

// A program sees only the error, so it also names the input the program should have sent.
const formatCodeModeIssues = (
  tool: Pick<Tool.Info, "name" | "options">,
  schema: Tool.ValueSchema<any>,
  issues: ReadonlyArray<StandardSchemaV1.Issue>,
  value: unknown,
) =>
  Effect.gen(function* () {
    const codemode = yield* Effect.promise(() => import("@opencode/codemode"))
    return formatInputIssues(
      effectiveName(tool),
      issues,
      value,
      codemode.jsonSchemaToTypeScript(inputJsonSchema(schema)),
    )
  })

const validateInput = (
  schema: Tool.ValueSchema<any>,
  value: unknown,
): Effect.Effect<StandardSchemaV1.Result<unknown>> => {
  if (isStandardSchema(schema)) return validateStandard(schema, value)
  return Effect.gen(function* () {
    const codec = Schema.isSchema(schema) ? schema : codecFor(schema)
    if (codec === undefined) return { value }
    return yield* Schema.decodeUnknownEffect(codec)(value, { errors: "all" }).pipe(
      Effect.match({
        onFailure: (error) => formatEffectIssues(error.issue),
        onSuccess: (value) => ({ value }),
      }),
    )
  })
}

const formatInputIssues = (
  tool: string,
  issues: ReadonlyArray<StandardSchemaV1.Issue>,
  value: unknown,
  signature?: string,
) => {
  const details = issues.slice(0, 5).map((issue) => {
    const path =
      issue.path?.reduce<string>((path, segment) => {
        const key = typeof segment === "object" ? segment.key : segment
        if (typeof key === "number") return `${path}[${key}]`
        return path === "" ? String(key) : `${path}.${String(key)}`
      }, "") || "root"
    return `- ${path}: ${issue.message}`
  })
  if (issues.length > 5) details.push(`- ...and ${issues.length - 5} more ${issues.length === 6 ? "issue" : "issues"}`)
  return `Invalid arguments for tool "${tool}":\n${details.join("\n")}${signature === undefined ? "" : `\n\nExpected input: ${signature}`}\n\nArguments provided:\n${JSON.stringify(value, null, 2)}\n\nUpdate the arguments and call the tool again.`
}

const jsonSchema = (schema: JsonSchema.JsonSchema) => {
  const draft =
    (typeof schema.$schema === "string" && schema.$schema.includes("draft-07")) || "definitions" in schema
      ? JsonSchema.fromSchemaDraft07(schema)
      : JsonSchema.fromSchemaDraft2020_12(schema)
  return Schema.make<Schema.Codec<unknown>>(SchemaRepresentation.fromJsonSchemaDocument(draft).ast)
}

const encodeOutput = (schema: Tool.ValueSchema<any>, value: unknown) => {
  if (Schema.isSchema(schema))
    return Schema.encodeEffect(schema)(value).pipe(
      Effect.mapError(
        (error) =>
          new Tool.Error({ message: `Tool returned an invalid value for its output schema: ${error.message}` }),
      ),
    )
  if (isStandardSchema(schema))
    return validateStandard(schema, value).pipe(
      Effect.flatMap((result) =>
        result.issues
          ? new Tool.Error({
              message: `Tool returned an invalid value for its output schema: ${result.issues.map((issue) => issue.message).join(", ")}`,
            })
          : Effect.succeed(result.value),
      ),
    )
  return Schema.decodeUnknownEffect(Schema.Json)(value).pipe(
    Effect.mapError(
      (error) => new Tool.Error({ message: `Tool returned a non-JSON value for its output schema: ${error.message}` }),
    ),
  )
}

const isStandardSchema = (schema: Tool.ValueSchema<any>): schema is StandardSchemaV1<any, any> =>
  (typeof schema === "object" || typeof schema === "function") && schema !== null && "~standard" in schema

const isStandardJSONSchema = (
  schema: StandardSchemaV1<any, any>,
): schema is StandardSchemaV1<any, any> & StandardJSONSchemaV1<any, any> => "jsonSchema" in schema["~standard"]

const validateStandard = (
  schema: StandardSchemaV1<any, any>,
  value: unknown,
): Effect.Effect<StandardSchemaV1.Result<unknown>> =>
  Effect.gen(function* () {
    const result = yield* Effect.try({ try: () => schema["~standard"].validate(value), catch: (error) => error })
    return result instanceof Promise ? yield* Effect.tryPromise({ try: () => result, catch: (error) => error }) : result
  }).pipe(
    Effect.match({
      onFailure: (error) => ({ issues: [{ message: error instanceof Error ? error.message : String(error) }] }),
      onSuccess: (result) => result,
    }),
  )

// Tool lists are rebuilt on every config change in every Location, so convert each schema once.
const inputJsonSchemas = new WeakMap<object, JsonSchema.JsonSchema>()
const outputJsonSchemas = new WeakMap<object, JsonSchema.JsonSchema>()

const cached = (cache: WeakMap<object, JsonSchema.JsonSchema>, schema: object, make: () => JsonSchema.JsonSchema) => {
  const hit = cache.get(schema)
  if (hit) return hit
  const value = make()
  cache.set(schema, value)
  return value
}

const inputJsonSchema = (schema: Tool.ValueSchema<any>): JsonSchema.JsonSchema => {
  if (schema === undefined || schema === null) return {}
  if (isStandardSchema(schema)) return cached(inputJsonSchemas, schema, () => standardJsonSchema(schema, "input"))
  if (!Schema.isSchema(schema)) return schema
  return cached(
    inputJsonSchemas,
    schema,
    () => emptyInputJsonSchema(schema) ?? withProperties(schema, toJsonSchema(schema)),
  )
}

// Inputs with no fields, such as `Record(String, Unknown)` or `StructWithRest(Struct({}), [Record(...)])`, emit an object
// schema without `properties`. Some providers (LM Studio) reject tool parameters without it, failing the whole request.
// Explicit `toJsonSchema` overrides are left as written.
const withProperties = (schema: Schema.Top, json: JsonSchema.JsonSchema): JsonSchema.JsonSchema =>
  json.type === "object" && !("properties" in json) && !hasJsonSchemaOverride(schema.ast)
    ? { ...json, properties: {} }
    : json

const hasJsonSchemaOverride = (ast: SchemaAST.AST) =>
  [ast.annotations, ...(ast.checks ?? []).map((check) => check.annotations)].some(
    (annotations) => annotations?.toJsonSchema !== undefined,
  )

// Effect emits `{ not: { type: "null" } }` for an empty struct; providers need tool parameters to describe an object.
const emptyInputJsonSchema = (schema: Schema.Top): JsonSchema.JsonSchema | undefined => {
  const { not, ...rest } = Schema.toJsonSchemaDocument(schema, { referencePolicy: () => undefined }).schema
  if (!isRecord(not) || not.type !== "null" || Object.keys(not).length !== 1) return undefined
  if (!Object.keys(rest).every((key) => annotationKeywords.has(key))) return undefined
  return { ...rest, type: "object", properties: {}, additionalProperties: false }
}

const annotationKeywords = new Set(["title", "description", "default", "examples", "readOnly", "writeOnly"])

const outputJsonSchema = (schema: Tool.ValueSchema<any>): JsonSchema.JsonSchema => {
  if (isStandardSchema(schema)) return cached(outputJsonSchemas, schema, () => standardJsonSchema(schema, "output"))
  return Schema.isSchema(schema) ? cached(outputJsonSchemas, schema, () => toJsonSchema(schema)) : schema
}

const standardJsonSchema = (schema: StandardSchemaV1<any, any>, io: "input" | "output"): JsonSchema.JsonSchema => {
  if (isStandardJSONSchema(schema)) return schema["~standard"].jsonSchema[io]({ target: "draft-2020-12" })
  if (schema instanceof $ZodType) return toJSONSchema(schema, { target: "draft-2020-12", io })
  throw new Error(`Schema vendor "${schema["~standard"].vendor}" does not support JSON Schema conversion`)
}

const toJsonSchema = (schema: Schema.Top): JsonSchema.JsonSchema => {
  const document = Schema.toJsonSchemaDocument(schema, { onExcessProperty: "error" })
  // Effect emits valid JSON Schema that some inference providers handle poorly. Simplify it
  // without changing validation: `{ type: "integer", allOf: [{ minimum: 0 }] }` becomes
  // `{ type: "integer", minimum: 0 }` only when no keyword would be overwritten. Named schemas
  // emit `$ref` plus root `$defs`; inline acyclic local references so providers receive the full
  // nested schema directly, then remove unused `$defs`. Recursive references stay intact because
  // expanding them would never terminate.
  const normalized = flattenAllOf(
    Object.keys(document.definitions).length === 0
      ? document.schema
      : { ...document.schema, $defs: document.definitions },
  )
  return dropDefinitionsIfResolved(inlineLocalReferences(normalized)) as JsonSchema.JsonSchema
}

const flattenAllOf = (value: unknown): unknown => {
  if (Array.isArray(value)) return value.map(flattenAllOf)
  if (typeof value !== "object" || value === null) return value

  // Effect adds the safe-integer range to every Schema.Int. Drop it so tool schemas don't change and
  // bust prompt caches.
  const integer = "type" in value && value.type === "integer"
  const schema = Object.fromEntries(
    Object.entries(value)
      .filter(
        ([key, item]) =>
          !integer ||
          !(
            (key === "minimum" && item === Number.MIN_SAFE_INTEGER) ||
            (key === "maximum" && item === Number.MAX_SAFE_INTEGER)
          ),
      )
      .map(([key, item]) => [key, flattenAllOf(item)]),
  )
  if (!Array.isArray(schema.allOf) || !schema.allOf.every(isRecord) || !canFlattenAllOf(schema.allOf, schema))
    return schema
  const { allOf, ...rest } = schema
  return flattenAllOf({ ...Object.assign({}, ...allOf), ...rest })
}

const canFlattenAllOf = (allOf: ReadonlyArray<Record<string, unknown>>, parent: Record<string, unknown>) => {
  const keys = new Set(Object.keys(parent).filter((key) => key !== "allOf"))
  return allOf.every((item) =>
    Object.keys(item).every((key) => {
      if (keys.has(key)) return false
      keys.add(key)
      return true
    }),
  )
}

const inlineLocalReferences = (
  value: unknown,
  definitions?: Record<string, unknown>,
  seen = new Set<string>(),
): unknown => {
  if (Array.isArray(value)) return value.map((item) => inlineLocalReferences(item, definitions, seen))
  if (!isRecord(value)) return value

  const localDefinitions = definitions ?? (isRecord(value.$defs) ? value.$defs : undefined)
  if (typeof value.$ref === "string" && localDefinitions) {
    const tokens = JsonPointer.parseUriFragment(value.$ref)
    const name = tokens?.length === 2 && tokens[0] === "$defs" ? tokens[1] : undefined
    if (name && !seen.has(name)) {
      const target = localDefinitions[name]
      if (target) {
        const { $ref: _, ...rest } = value
        const resolvedTarget = inlineLocalReferences(target, localDefinitions, new Set(seen).add(name))
        const resolvedSiblings = inlineLocalReferences(rest, localDefinitions, seen)
        if (!isRecord(resolvedTarget) || !isRecord(resolvedSiblings)) return resolvedTarget
        if (canMergeRecords(resolvedTarget, resolvedSiblings)) return { ...resolvedTarget, ...resolvedSiblings }
        return { allOf: [resolvedTarget, resolvedSiblings] }
      }
    }
  }

  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [key, inlineLocalReferences(item, localDefinitions, seen)]),
  )
}

const canMergeRecords = (left: Record<string, unknown>, right: Record<string, unknown>) =>
  Object.keys(left).every((key) => !(key in right))

const dropDefinitionsIfResolved = (value: unknown): unknown => {
  if (!isRecord(value) || hasLocalReference(value)) return value
  const { $defs: _, ...rest } = value
  return rest
}

const hasLocalReference = (value: unknown): boolean => {
  if (Array.isArray(value)) return value.some(hasLocalReference)
  if (!isRecord(value)) return false
  if (typeof value.$ref === "string" && value.$ref.startsWith("#/$defs/")) return true
  return Object.values(value).some(hasLocalReference)
}

// Some providers reject raw NUL bytes in prompts. Replace with U+2400 so delimited fields stay distinct,
// NUL-only output stays non-empty, and UTF-16 length is preserved; structured `output` stays untouched.
export const replaceNul = (text: string) => (text.includes("\0") ? text.replaceAll("\0", "␀") : text)

export const normalizeContent = (value: string | ReadonlyArray<Tool.Content> | undefined, output?: unknown) => {
  if (typeof value === "string") return [{ type: "text" as const, text: replaceNul(value) }]
  if (value !== undefined && value.length > 0)
    return value.map((item) => {
      if (item.type !== "text") return item
      const text = replaceNul(item.text)
      return text === item.text ? item : { ...item, text }
    })
  return [{ type: "text" as const, text: replaceNul(stringify(output)) }]
}

export const stringify = (value: unknown) => {
  if (typeof value === "string") return value
  try {
    return JSON.stringify(value) ?? String(value)
  } catch {
    return String(value)
  }
}

export const normalizedName = (tool: Pick<Tool.Info, "name">) => tool.name.replace(/[^a-zA-Z0-9_-]/g, "_")

export const effectiveName = (tool: Pick<Tool.Info, "name" | "options">) =>
  tool.options?.namespace === undefined
    ? normalizedName(tool)
    : `${tool.options.namespace.replaceAll(".", "_")}_${normalizedName(tool)}`

export const defaultCodeMode = (tool: Pick<Tool.Info, "options">) => tool.options?.codemode !== false

/** For `Effect.mapError`: keep a `ToolFailure` as is, wrap anything else with `message`. */
export const toolFailure = (message: string) => (error: unknown) =>
  error instanceof ToolFailure ? error : new ToolFailure({ message, error })
