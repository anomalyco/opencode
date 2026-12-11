export * as CodeModeGenerate from "./generate.js"

import { Extension, Host } from "@opencode/codemode"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { ImageAspect, VideoAspect } from "@opencode/schema/generate"
import { isRecord } from "@opencode/util/record"
import { Context, Effect, Layer, Ref, Result, Schema, Scope } from "effect"
import { Flag } from "../flag.js"
import { Instructions } from "../instructions/index.js"
import type { SessionSchema } from "../session/schema.js"
import { settleError } from "../tool/runtime.js"
import { CodeModeExecution } from "./execution.js"

export const Capability = Schema.Literals(["image", "video", "transcription", "classify"])
export type Capability = typeof Capability.Type

/** The tools the generation DSL replaces in the Code Mode catalog, each once its capability is registered. */
export const replaces: Readonly<Record<string, Capability>> = {
  generate_image: "image",
  generate_video: "video",
  classify: "classify",
}

/** A model a capability can use, as `generate.models()` returns it. */
export interface ModelInfo {
  /** `"providerID/modelID"`. */
  readonly id: string
  readonly name: string
  /** What the model accepts besides the capability's own input (text, or audio for transcription). */
  readonly accepts: ReadonlyArray<string>
  readonly variants: ReadonlyArray<string>
}

/** The capabilities a session can call, each with its models, default first. */
export const Catalog = Schema.Array(
  Schema.Struct({
    capability: Capability,
    models: Schema.Array(Schema.Struct({ id: Schema.String, options: Schema.optionalKey(Schema.String) })),
  }),
)
export type Catalog = typeof Catalog.Type

const Path = Schema.String.check(Schema.isMinLength(1))
const Prompt = Schema.String.check(Schema.isMinLength(1))

export const ImageInput = Schema.Struct({
  prompt: Prompt,
  model: Schema.optionalKey(Schema.String),
  path: Schema.optionalKey(Path),
  images: Schema.optionalKey(Schema.Array(Path).check(Schema.isMinLength(1), Schema.isMaxLength(8))),
  aspect: Schema.optionalKey(ImageAspect),
})
export type ImageInput = typeof ImageInput.Type

export const VideoInput = Schema.Struct({
  prompt: Prompt,
  model: Schema.optionalKey(Schema.String),
  path: Schema.optionalKey(Path),
  image: Schema.optionalKey(Path),
  end: Schema.optionalKey(Path),
  references: Schema.optionalKey(Schema.Array(Path).check(Schema.isMinLength(1))),
  duration: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))),
  aspect: Schema.optionalKey(VideoAspect),
  resolution: Schema.optionalKey(Schema.String),
  sound: Schema.optionalKey(Schema.Boolean),
})
export type VideoInput = typeof VideoInput.Type

export const TranscriptionInput = Schema.Struct({
  audio: Path,
  model: Schema.optionalKey(Schema.String),
  path: Schema.optionalKey(Path),
  language: Schema.optionalKey(Schema.String),
  prompt: Schema.optionalKey(Schema.String),
})
export type TranscriptionInput = typeof TranscriptionInput.Type

const ClassifyOptions = Schema.Struct({ model: Schema.optionalKey(Schema.String) })

export interface ClassifyInput {
  readonly input: unknown
  readonly questions: unknown
  readonly model?: string
}

/** A saved file, with the model that made it. */
export interface Saved {
  readonly path: string
  /** Every file, when the model made more than one. */
  readonly paths?: ReadonlyArray<string>
  readonly model: string
}

export interface Transcript {
  readonly text: string
  readonly model: string
  readonly path?: string
  readonly language?: string
}

/** What a durable `generate.video()` call keeps across a suspend. */
export type VideoData = Schema.Json

type Execution = CodeModeExecution.Service["Service"]

interface Handler {
  /** The permission action whose deny rule turns the capability off, as it removes the tool it stands for. */
  readonly permission: string
  /** The models available to the session, default first. Empty while none is or the capability is turned off. */
  readonly models: (sessionID: SessionSchema.ID) => Effect.Effect<ReadonlyArray<ModelInfo>>
}

/** What runs each capability; the plugin that owns its tool or service registers it. */
export interface Implementations {
  readonly image: Handler & { readonly run: (input: ImageInput, execution: Execution) => Effect.Effect<Saved, Error> }
  readonly video: Handler & {
    readonly start: (input: VideoInput, execution: Execution) => Effect.Effect<VideoData, Error>
    readonly wait: (data: VideoData, execution: Execution) => Effect.Effect<Saved, Error>
    readonly cancel: (data: VideoData, execution: Execution) => Effect.Effect<void>
  }
  readonly transcription: Handler & {
    readonly run: (input: TranscriptionInput, execution: Execution) => Effect.Effect<Transcript, Error>
  }
  readonly classify: Handler & {
    readonly run: (input: ClassifyInput, execution: Execution) => Effect.Effect<unknown, Error>
  }
}

export interface Interface {
  /** Installs a capability's implementation for this Location until the scope closes. */
  readonly register: <C extends Capability>(
    capability: C,
    implementation: Implementations[C],
  ) => Effect.Effect<void, never, Scope.Scope>
  readonly current: Effect.Effect<Partial<Implementations>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeGenerate") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const current = yield* Ref.make<Partial<Implementations>>({})
    return Service.of({
      register: (capability, implementation) =>
        Effect.acquireRelease(
          Ref.update(current, (value) => ({ ...value, [capability]: implementation })),
          () =>
            Ref.update(current, (value) => {
              if (value[capability] !== implementation) return value
              const { [capability]: _, ...rest } = value
              return rest
            }),
        ).pipe(Effect.asVoid),
      current: Ref.get(current),
    })
  }),
)

/**
 * Whether plugins register their capabilities. Read once when a plugin starts, like `codemode_agents`: the DSL needs
 * full Code Mode, and a session only uses it while `codemode_generate` is still on.
 */
export const enabled = Effect.all([Flag.enabled("codemode_generate"), Flag.enabled("full_codemode")]).pipe(
  Effect.map(([generate, full]) => generate && full),
)

export const node = makeLocationNode({ service: Service, layer, deps: [] })

/** For runs without the generation DSL, whose environment still names this service. */
export const unavailable = Service.of({ register: () => Effect.void, current: Effect.succeed({}) })

const CAPABILITIES = Capability.literals

/**
 * The capabilities a session may call, each with its models, default first: those registered, with at least one
 * model, whose permission the session's policy doesn't deny.
 */
export const catalog = (
  implementations: Partial<Implementations>,
  sessionID: SessionSchema.ID,
  denied: (action: string) => boolean,
): Effect.Effect<Catalog> =>
  Effect.forEach(CAPABILITIES, (capability) => {
    const implementation = implementations[capability]
    if (implementation === undefined || denied(implementation.permission)) return Effect.succeed([])
    return implementation
      .models(sessionID)
      .pipe(
        Effect.map((models) =>
          models.length === 0 ? [] : [{ capability, models: models.map((model) => entry(model)) }],
        ),
      )
  }).pipe(Effect.map((entries) => entries.flat()))

const entry = (model: ModelInfo) => {
  const options = [
    ...(model.accepts.length === 0 ? [] : [`takes ${model.accepts.join(", ")}`]),
    ...(model.variants.length === 0 ? [] : [`variants ${model.variants.join(", ")}`]),
  ].join("; ")
  return options === "" ? { id: model.id } : { id: model.id, options }
}

// prettier-ignore
const usage: Record<Capability, string> = {
  image: "- `await generate.image({ prompt, model?, path?, images?, aspect? })` → `{ path, model }`; `images`: paths to edit or reference",
  video: "- `await generate.video({ prompt, model?, path?, image?, duration?, aspect? })` → `{ path, model }`; `image`: first frame's path",
  transcription: "- `await generate.transcription({ audio, model?, path? })` → `{ text, model }`",
  classify: '- `await classify(input, [{ name, type: "predicate" | "choice" | "score", instructions, choices?, levels? }], { model? })` → `{ [name]: { probability | choice | score } }`; `input`: text, `{ file: path }` or an array',
}

const call = (capability: Capability) => (capability === "classify" ? "`classify()`" : `\`generate.${capability}()\``)

const modelLine = (item: Catalog[number]) =>
  `- ${item.capability}: ${item.models.map((model) => `${model.id}${model.options ? ` [${model.options}]` : ""}`).join(", ")}`

export const render = (value: Catalog) =>
  [
    "## Generation DSL",
    "",
    "A small built-in DSL of global functions in `execute` scripts, not `tools.*`. Each call resolves once its result is saved. Only generate when asked.",
    ...value.map((item) => usage[item.capability]),
    "",
    "`generate.models(capability?)` gives each model's options. Omit `model` for the default, listed first:",
    ...value.map(modelLine),
  ].join("\n")

/**
 * What changed since the last render: capabilities that appeared or went away, and models added or removed. A change
 * longer than a full render restates the guide instead.
 */
export const update = (previous: Catalog, current: Catalog) => {
  const before = new Map(previous.map((item) => [item.capability, item]))
  const after = new Map(current.map((item) => [item.capability, item]))
  const lines = CAPABILITIES.flatMap((capability) => {
    const old = before.get(capability)
    const now = after.get(capability)
    if (old === undefined && now === undefined) return []
    if (old === undefined) return [`${call(capability)} is now available:`, usage[capability], modelLine(now!)]
    if (now === undefined) return [`${call(capability)} is no longer available; don't call it.`]
    const oldIDs = new Set(old.models.map((model) => model.id))
    const newIDs = new Set(now.models.map((model) => model.id))
    const removed = old.models.filter((model) => !newIDs.has(model.id)).map((model) => model.id)
    const added = now.models.filter((model) => !oldIDs.has(model.id))
    const changedDefault = old.models[0]?.id !== now.models[0]?.id
    const changedOptions = now.models.filter((model) => {
      const was = old.models.find((item) => item.id === model.id)
      return was !== undefined && was.options !== model.options
    })
    return [
      ...(removed.length === 0
        ? []
        : [
            `${call(capability)} model ${removed.join(", ")} ${removed.length === 1 ? "was" : "were"} removed; don't use ${removed.length === 1 ? "it" : "them"}.`,
          ]),
      ...(added.length === 0 && changedOptions.length === 0
        ? []
        : [
            `${call(capability)} ${added.length > 0 ? "added" : "updated"} model ${[...added, ...changedOptions]
              .map((model) => `${model.id}${model.options ? ` [${model.options}]` : ""}`)
              .join(", ")}.`,
          ]),
      ...(changedDefault && now.models[0] !== undefined
        ? [`${call(capability)} now defaults to ${now.models[0].id}.`]
        : []),
    ]
  })
  if (lines.length === 0) return undefined
  const text = ["Generation DSL updated:", ...lines].join("\n")
  const replacement = `Generation DSL updated. This replaces the earlier guide:\n\n${render(current)}`
  return text.length < replacement.length ? text : replacement
}

const instructionsKey = Instructions.Key.make("core/codemode-generate")
const instructionsCodec = Schema.toCodecJson(Catalog)

/** The guide to the generation DSL, sent while the session's Code Mode has it and at least one capability. */
export const instructions = (value: Catalog | undefined): Instructions.List =>
  Instructions.make({
    key: instructionsKey,
    codec: instructionsCodec,
    read: Effect.succeed(value === undefined || value.length === 0 ? Instructions.removed : value),
    render: {
      initial: render,
      changed: update,
      removed: () => "The generation DSL is no longer available; don't call `generate.*` or `classify()`.",
    },
  })

/** The script's `generate` namespace and `classify` global. */
export const extension = Extension.make({
  name: "generate",
  globals: {
    generate: {
      image: Host.fn(
        (args) =>
          Effect.gen(function* () {
            const input = yield* parse(ImageInput, "generate.image", args[0])
            const implementation = yield* implementationOf("image")
            return yield* implementation.run(input, yield* CodeModeExecution.Service)
          }).pipe(Effect.mapError(scriptError)),
        { type: "async", idempotent: true },
      ),
      video: Host.durableFn({
        start: (args) =>
          Effect.gen(function* () {
            const input = yield* parse(VideoInput, "generate.video", args[0])
            const implementation = yield* implementationOf("video")
            return yield* implementation.start(input, yield* CodeModeExecution.Service)
          }).pipe(Effect.mapError(scriptError)),
        wait: (data) =>
          Effect.gen(function* () {
            const implementation = yield* implementationOf("video")
            return yield* implementation.wait(data, yield* CodeModeExecution.Service)
          }).pipe(Effect.mapError(scriptError)),
        cancel: (data) =>
          Effect.gen(function* () {
            const implementation = yield* implementationOf("video")
            yield* implementation.cancel(data, yield* CodeModeExecution.Service)
          }).pipe(Effect.ignore),
      }),
      transcription: Host.fn(
        (args) =>
          Effect.gen(function* () {
            const input = yield* parse(TranscriptionInput, "generate.transcription", args[0])
            const implementation = yield* implementationOf("transcription")
            return yield* implementation.run(input, yield* CodeModeExecution.Service)
          }).pipe(Effect.mapError(scriptError)),
        { type: "async", idempotent: true },
      ),
      models: Host.fn(
        (args) =>
          Effect.gen(function* () {
            const capability = args[0]
            if (capability !== undefined && !Schema.is(Capability)(capability))
              return yield* Effect.fail(
                new TypeError(`generate.models(capability?) takes one of: ${CAPABILITIES.join(", ")}.`),
              )
            const service = yield* Service
            const implementations = yield* service.current
            const execution = yield* CodeModeExecution.Service
            const listed = yield* Effect.forEach(CAPABILITIES, (item) => {
              const implementation = implementations[item]
              if (implementation === undefined || (capability !== undefined && capability !== item))
                return Effect.succeed([])
              return implementation
                .models(execution.sessionID)
                .pipe(
                  Effect.map((models) =>
                    models.length === 0
                      ? []
                      : [[item, models.map((model, index) => ({ ...model, default: index === 0 }))] as const],
                  ),
                )
            })
            const found = Object.fromEntries(listed.flat())
            return capability === undefined ? found : (found[capability] ?? [])
          }),
        { type: "async", idempotent: true },
      ),
    },
    classify: Host.fn(
      (args) =>
        Effect.gen(function* () {
          const options = yield* parse(ClassifyOptions, "classify", args[2] ?? {})
          const implementation = yield* implementationOf("classify")
          return yield* implementation.run(
            { input: args[0], questions: args[1], ...(options.model === undefined ? {} : { model: options.model }) },
            yield* CodeModeExecution.Service,
          )
        }).pipe(Effect.mapError(scriptError)),
      { type: "async", idempotent: true },
    ),
  },
})

/** A row for the execute call's progress: which DSL function ran, and with what. */
export const display = (name: string, args: ReadonlyArray<unknown>) => {
  const options = name === "classify" ? args[2] : args[0]
  if (!isRecord(options)) return {}
  return Object.fromEntries(
    ["prompt", "audio", "path", "model"].flatMap((key) => {
      const value = options[key]
      if (typeof value !== "string") return []
      return [[key, value.length > 200 ? `${value.slice(0, 199)}…` : value]]
    }),
  )
}

// A permission refusal reads as the policy's reason or the user's correction; another failure keeps its cause.
const scriptError = (error: Error) => {
  const settled = settleError(error)
  const cause = settled.error instanceof Error ? settled.error.message : undefined
  return new Error(cause === undefined || cause === settled.message ? settled.message : `${settled.message}: ${cause}`)
}

const implementationOf = <C extends Capability>(capability: C) =>
  Effect.gen(function* () {
    const service = yield* Service
    const implementation = (yield* service.current)[capability]
    if (implementation !== undefined) return implementation
    return yield* Effect.fail(new Error(`${call(capability).replaceAll("`", "")} is not available in this session.`))
  })

const parse = <S extends typeof ImageInput | typeof VideoInput | typeof TranscriptionInput | typeof ClassifyOptions>(
  schema: S,
  name: string,
  value: unknown,
): Effect.Effect<S["Type"], TypeError> => {
  const decoded = Schema.decodeUnknownResult(schema)(value ?? {}, { errors: "all", onExcessProperty: "error" })
  if (Result.isSuccess(decoded)) return Effect.succeed(decoded.success as S["Type"])
  return Effect.fail(
    new TypeError(
      `${name}() options are invalid (valid options: ${Object.keys(schema.fields).join(", ")}): ${decoded.failure.message}`,
    ),
  )
}
