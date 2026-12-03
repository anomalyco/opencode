export * as Tool from "./tool.js"

import { Effect, Exit, JsonSchema, Schema } from "effect"
import type { StandardSchemaV1 } from "@standard-schema/spec"
import type { Agent } from "./agent.js"
import type { Automation } from "./automation.js"
import type { Session } from "./session.js"
import type { SessionMessage } from "./session-message.js"

export type Metadata = Readonly<Record<string, any>>

const field = Schema.optionalKey(Schema.String)

/**
 * Optional wire encoding of a tool's single required string field. Execution still receives the object.
 *
 * `field` names that required string field, so the tool can have other parameters. Models that take raw text then set
 * those on an optional first line, which the AI package describes and parses; the format constrains the rest.
 */
export const Freeform = Schema.Union([
  Schema.Struct({ type: Schema.Literal("text"), field }),
  Schema.Struct({ type: Schema.Literal("regex"), pattern: Schema.String, field }),
  Schema.Struct({ type: Schema.Literal("lark"), grammar: Schema.String, field }),
]).annotate({ identifier: "Tool.Freeform" })
export type Freeform = typeof Freeform.Type

export const FreeformFormat = Schema.Literals(Freeform.members.map((member) => member.fields.type.literal)).annotate({
  identifier: "Tool.FreeformFormat",
})

export const CallID = Schema.String.pipe(Schema.brand("Tool.CallID"))
export type CallID = typeof CallID.Type

export interface Context {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly messageID: SessionMessage.ID
  readonly id: CallID
  readonly progress: (update: Metadata) => Effect.Effect<void>
  /**
   * Completes when the user asks the call to stop. A tool that awaits it can stop its work and fail with what it
   * has; a tool that does not is interrupted.
   */
  readonly cancel?: Effect.Effect<void>
  /** True when the tool is invoked from inside Code Mode (`execute`). */
  readonly codemode?: boolean
  /**
   * Set when an automation's code makes the call. No model waits on it, and nobody hears about work it leaves
   * running, so a tool must finish its work within the call.
   */
  readonly automation?: { readonly id: Automation.ID }
  /** Calls other tools from inside this one. */
  readonly tool: Calls
  /**
   * Saves a durable execute's data on its running call, so a new process can `wait` on it after a restart. Present
   * only for a direct call whose execute is durable.
   */
  readonly durable?: (data: Schema.Json) => Effect.Effect<void>
  /**
   * Whether this server is handing its work to the next one. A durable call then stays running for that process to
   * take over instead of being cancelled.
   */
  readonly handoff?: () => boolean
}

export interface Calls {
  /**
   * Calls another registered tool as part of this call: the same input checks, `execute` hooks and permission rules as
   * a call the model makes, with permission requests shown on this call. Fails with the tool's error.
   */
  readonly call: (name: string, input: unknown) => Effect.Effect<Result, Error>
}

export interface Namespace {
  readonly name: string
  readonly description: string
}

export interface Options<
  CMInput extends ValueSchema<any> = ValueSchema<any>,
  CMOutput extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
> {
  readonly namespace?: string
  readonly permission?: string
  readonly codemode?:
    | boolean
    | {
        readonly pinned?: boolean
        readonly description?: string
        readonly input?: CMInput
        readonly output?: CMOutput
        /**
         * Safe to interrupt at a Code Mode suspend and run again on resume with the same key. Set it only for tools
         * whose execution has no side effects, or whose repeated execution is harmless.
         */
        readonly idempotent?: boolean
      }
  /** @deprecated Use `codemode.pinned` instead. Removed in the next minor. */
  readonly pinned?: boolean
}

export type ValueSchema<A = unknown> = Schema.Codec<A, any> | StandardSchemaV1<any, A> | JsonSchema.JsonSchema

type InputValue<S> = 0 extends 1 & S
  ? any
  : S extends Schema.Codec<infer A, any>
    ? A
    : S extends StandardSchemaV1<any, infer A>
      ? A
      : unknown
type OutputValue<S> = 0 extends 1 & S
  ? any
  : S extends undefined
    ? never
    : S extends Schema.Codec<infer A, any>
      ? A
      : S extends StandardSchemaV1<infer A, any>
        ? A
        : any

export class Error extends Schema.TaggedError<Error>()("Tool.Error", {
  message: Schema.String,
  error: Schema.optional(Schema.Defect()),
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
}) {}

export interface TextContent extends Schema.Schema.Type<typeof TextContent> {}
export const TextContent = Schema.Struct({
  type: Schema.Literal("text"),
  text: Schema.String,
}).annotate({ identifier: "Tool.TextContent" })

export interface FileContent extends Schema.Schema.Type<typeof FileContent> {}
export const FileContent = Schema.Struct({
  type: Schema.Literal("file"),
  uri: Schema.String,
  mime: Schema.String,
  name: Schema.optional(Schema.String),
}).annotate({ identifier: "Tool.FileContent" })

export const Content = Schema.Union([TextContent, FileContent])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Tool.Content" })
export type Content = Schema.Schema.Type<typeof Content>

export interface Result<Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined> {
  readonly output?: OutputValue<Output>
  readonly content?: string | ReadonlyArray<Content>
  readonly metadata?: Metadata
}

export type Info<
  Input extends ValueSchema<any> = ValueSchema<any>,
  Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
  CMInput extends ValueSchema<any> = Input,
  CMOutput extends ValueSchema<any> | undefined = Output,
> = {
  readonly name: string
  readonly input: Input
  readonly freeform?: Freeform
  readonly description: string
  /** A plain function, `Tool.idempotent(fn)` or `Tool.durable({ start, wait, cancel })`. */
  readonly execute: Execute<InputValue<Input> | InputValue<CMInput>, Output | CMOutput>
  readonly output?: Output
  readonly options?: Options<CMInput, CMOutput>
}

/** What a tool runs for a call. */
export type Execute<Input = any, Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined> = (
  input: Input,
  context: Context,
) => Effect.Effect<Result<Output>, Error>

const IdempotentKey: unique symbol = Symbol.for("@opencode/Tool/idempotent")
const DurableKey: unique symbol = Symbol.for("@opencode/Tool/durable")

/** An execute safe to interrupt at a Code Mode suspend and run again on resume with the same key. */
export type Idempotent<
  Input = any,
  Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
> = Execute<Input, Output> & { readonly [IdempotentKey]: true }

/**
 * The phases of a durable tool call. `start` begins the work and returns JSON data holding everything `wait` and
 * `cancel` need, even in a fresh process; `wait` settles it; `cancel` stops it when the call is really aborted.
 */
export interface DurableOptions<
  Input = any,
  Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
  Data extends Schema.Json = Schema.Json,
> {
  readonly start: (input: Input, context: Context) => Effect.Effect<Data, Error>
  readonly wait: (data: Data, context: Context) => Effect.Effect<Result<Output>, Error>
  readonly cancel: (data: Data) => Effect.Effect<void, Error>
  /**
   * What a call reports when a new process takes it over, before its `wait` runs there: its work is moved to the
   * background. Defaults to a short notice.
   */
  readonly background?: (
    data: Data,
    context: Context,
  ) => Effect.Effect<Pick<Result<Output>, "content" | "metadata">, Error>
  /**
   * The background-result notice a new process sends once a call it took over settles. Defaults to the wait's content.
   */
  readonly notice?: (input: {
    readonly data: Data
    readonly jobID: string
    readonly state: "completed" | "cancelled" | "error"
    readonly result?: Result<Output>
    readonly error?: string
  }) => { readonly text: string; readonly description?: string; readonly metadata?: Metadata }
}

/** An execute whose work survives a Code Mode suspend and reconnects through its JSON data. */
export type Durable<
  Input = any,
  Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
  Data extends Schema.Json = Schema.Json,
> = Execute<Input, Output> & { readonly [DurableKey]: DurableOptions<Input, Output, Data> }

/** Direct calls run `execute`; a Code Mode call may be interrupted at a suspend and run again on resume. */
export const idempotent = <Input, Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined>(
  execute: Execute<Input, Output> & { readonly [DurableKey]?: never },
): Idempotent<Input, Output> => {
  if (durablePhases(execute)) throw new globalThis.Error("A durable execute can't also be idempotent")
  return Object.assign((input: Input, context: Context) => execute(input, context), { [IdempotentKey]: true as const })
}

/**
 * A direct call runs `start` then `wait` in the same process, and `cancel` when `wait` fails, dies or is interrupted
 * after `start` returned, unless the server is handing its work over: then the call stays running and the next process
 * waits on the data saved when `start` returned. A Code Mode call runs the phases durably: a suspend detaches the work,
 * and resume waits on it again.
 */
export const durable = <
  Input,
  Output extends ValueSchema<any> | undefined = ValueSchema<any> | undefined,
  Data extends Schema.Json = Schema.Json,
>(
  options: DurableOptions<Input, Output, Data>,
): Durable<Input, Output, Data> =>
  Object.assign(
    (input: Input, context: Context) =>
      // Nothing between start returning and wait running can be interrupted, so started work is always waited on,
      // saved for the next process, or cancelled.
      Effect.uninterruptibleMask((restore) =>
        Effect.flatMap(restore(Effect.suspend(() => options.start(input, context))), (data) =>
          Effect.flatMap(
            Effect.suspend(() => context.durable?.(data) ?? Effect.void),
            () =>
              restore(Effect.suspend(() => options.wait(data, context))).pipe(
                Effect.onExit((exit) =>
                  // A handoff leaves the work for the next process, which waits on the saved data.
                  Exit.isSuccess(exit) || context.handoff?.() === true
                    ? Effect.void
                    : Effect.ignoreCause(Effect.suspend(() => options.cancel(data))),
                ),
              ),
          ),
        ),
      ),
    { [DurableKey]: options },
  )

export const isIdempotent = (execute: unknown): boolean =>
  typeof execute === "function" && (execute as Partial<Idempotent>)[IdempotentKey] === true

/** The phases of a durable execute, or undefined for any other. */
export const durablePhases = (execute: unknown): DurableOptions<unknown> | undefined =>
  typeof execute === "function"
    ? ((execute as Partial<Durable>)[DurableKey] as DurableOptions<unknown> | undefined)
    : undefined
