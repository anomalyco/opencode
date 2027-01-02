export * as MediaModel from "./media-model.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Stream } from "effect"
import { Environment } from "../../environment/index.js"
import { Model } from "../../model.js"
import { BackgroundResult } from "../../session/background-result.js"

type Kind = "image" | "video" | "decision"

interface Configured {
  readonly providerID: string
  readonly model: string
  readonly variant?: Model.VariantID
}

interface ResolveOptions<E, CE> {
  readonly kind: Kind
  readonly configured?: Effect.Effect<Configured | undefined, CE>
  readonly providerID: Effect.Effect<string | undefined, E>
  readonly images?: boolean
  readonly modalities?: readonly string[]
  readonly fallbackNote?: boolean
}

export const resolveModel = Effect.fnUntraced(function* <E, CE>(
  input: string | undefined,
  available: readonly Model.Info[],
  options: ResolveOptions<E, CE>,
) {
  if (!input) {
    const configured = options.configured ? yield* options.configured : undefined
    const preferred = configured
      ? available.find((model) => model.providerID === configured.providerID && model.id === configured.model)
      : undefined
    const variantMissing =
      configured?.variant !== undefined &&
      preferred !== undefined &&
      !preferred.variants.some((variant) => variant.id === configured.variant)
    const required = options.modalities ?? []
    if (preferred && !variantMissing && (!options.images || acceptsImages(preferred)) && acceptsModalities(preferred, required))
      return { model: preferred, variant: configured?.variant }

    const model = defaultModel(available, {
      providerID: yield* options.providerID,
      images: options.images === true,
      modalities: required,
    })
    if (!model)
      return yield* new ToolFailure({
        message:
          options.kind === "image" && options.images
            ? "None of the available image models accept input images."
            : required.length > 0 && available.length > 0
              ? `None of the available ${options.kind} models accept ${required.join(", ")} input.`
              : `No ${options.kind} model is available.`,
      })
    if (!configured || !options.fallbackNote) return { model }
    const ref = `${configured.providerID}/${configured.model}${configured.variant ? `#${configured.variant}` : ""}`
    const missingModalities = preferred ? required.filter((item) => !acceptsModality(preferred, item)) : []
    const reason = !preferred
      ? "isn't available"
      : variantMissing
        ? `has no variant "${configured.variant}"`
        : options.images && !acceptsImages(preferred)
          ? "doesn't accept input images"
          : missingModalities.length === 1 && missingModalities[0] === "image"
            ? "doesn't accept input images"
            : `doesn't accept ${missingModalities.join(", ")} input`
    return { model, note: ` ${ref} ${reason}; used ${model.providerID}/${model.id}.` }
  }

  const ref = yield* Effect.try({
    try: () => Model.Ref.parse(input),
    catch: () =>
      new ToolFailure({
        message:
          options.kind === "decision"
            ? `Invalid model "${input}". Use "providerID/modelID".`
            : `Invalid model "${input}". Use "providerID/modelID" or "providerID/modelID#variant".`,
      }),
  })
  const model = available.find((model) => model.providerID === ref.providerID && model.id === ref.id)
  if (model === undefined)
    return yield* new ToolFailure({
      message: `Model "${ref.providerID}/${ref.id}" is not an available ${options.kind} model. Use the models tool with type: "${options.kind}" to see what is available.`,
    })
  if (options.kind === "decision") {
    const missing = (options.modalities ?? []).filter((m) => !acceptsModality(model, m))
    if (missing.length > 0) {
      const capable = available.filter((item) => acceptsModalities(item, options.modalities ?? [])).slice(0, 3)
      return yield* new ToolFailure({
        message:
          capable.length === 0
            ? `Model "${ref.providerID}/${ref.id}" does not accept ${missing.join(", ")} input, and no available decision model does.`
            : `Model "${ref.providerID}/${ref.id}" does not accept ${missing.join(", ")} input. Decision models that do: ${capable.map((item) => `${item.providerID}/${item.id}`).join(", ")}.`,
      })
    }
    return { model }
  }
  if (ref.variant !== undefined && !model.variants.some((variant) => variant.id === ref.variant))
    return yield* new ToolFailure({
      message:
        model.variants.length === 0
          ? `Model "${ref.providerID}/${ref.id}" has no variants. Omit the variant.`
          : `Variant "${ref.variant}" is not available for "${ref.providerID}/${ref.id}". Available: ${model.variants.map((variant) => variant.id).join(", ")}.`,
    })
  if (options.images && !acceptsImages(model)) {
    const capable = available.filter(acceptsImages).slice(0, 3)
    return yield* new ToolFailure({
      message:
        capable.length === 0
          ? `Model "${ref.providerID}/${ref.id}" does not accept input images, and no available image model does.`
          : `Model "${ref.providerID}/${ref.id}" does not accept input images. Image models that do: ${capable.map((model) => `${model.providerID}/${model.id}`).join(", ")}.`,
    })
  }
  return { model, variant: ref.variant }
})

/** The newest model from the session's provider, otherwise the newest available one. */
export function defaultModel(
  available: readonly Model.Info[],
  input: { readonly providerID?: string; readonly images: boolean; readonly modalities?: readonly string[] },
) {
  const required = input.modalities ?? []
  const candidates = available.filter(
    (model) => (!input.images || acceptsImages(model)) && acceptsModalities(model, required),
  )
  return candidates.find((model) => model.providerID === input.providerID) ?? candidates[0]
}

export function configuredModel<M>(value: { readonly model?: M } | boolean | undefined) {
  return typeof value === "object" ? value.model : undefined
}

export const observeAvailability = Effect.fnUntraced(function* (ctx: Context, wanted: Effect.Effect<boolean>) {
  let enabled = false
  const refresh = wanted.pipe(
    Effect.flatMap((next) => {
      if (next === enabled) return Effect.void
      enabled = next
      return ctx.tool.reload()
    }),
  )
  yield* ctx.event.subscribe({ types: ["model.updated"] }).pipe(
    Stream.runForEach(() => refresh),
    Effect.forkScoped({ startImmediately: true }),
  )
  enabled = yield* wanted
  return () => enabled
})

/** Bounds in-flight chunk reads to stay under workerd's 8 MiB link waiting limit and 128 MiB DO isolate heap. */
const READ_IN_FLIGHT = 4 * 1024 * 1024

/**
 * Stream a local file in bounded chunks into a single buffer, enforcing `maxBytes` on the resolved
 * target (including through symlinks, since `files.stat` does not follow them) and avoiding
 * whole-file base64 JSON messages over remote machine links.
 */
export const readFileBytes = Effect.fn("MediaModel.readFileBytes")(function* (
  files: Environment.Files,
  absolute: string,
  value: string,
  maxBytes: number,
) {
  const notFound = () => new ToolFailure({ message: `File not found: ${value}` })
  const isDir = () => new ToolFailure({ message: `${value} is a directory, not a file.` })
  const tooLarge = () => new ToolFailure({ message: `${value} is larger than ${Math.round(maxBytes / (1024 * 1024))} MiB.` })
  const info = yield* files.stat(absolute).pipe(Effect.catchTag("Environment.NotFound", notFound))
  if (info.type === "directory") return yield* isDir()
  if (info.type !== "symlink" && info.size > maxBytes) return yield* tooLarge()
  const state: { buffer?: Uint8Array; knownSize: number; written: number } = {
    knownSize: info.type === "symlink" ? 0 : info.size,
    written: 0,
  }
  yield* Environment.readAhead(
    { offset: 0, bytesToRead: maxBytes + 1 },
    (offset, length) =>
      files.read(absolute, { offset, length }).pipe(
        Effect.catchTag("Environment.NotFound", notFound),
        Effect.catchTag("Environment.WrongKind", (error) =>
          Effect.fail(error.actual === "directory" ? isDir() : error),
        ),
        Effect.flatMap((result) => {
          if (result.info.size > maxBytes) return Effect.fail(tooLarge())
          state.knownSize = result.info.size
          return Effect.succeed(result.bytes)
        }),
      ),
    READ_IN_FLIGHT,
  ).pipe(
    Stream.runForEach((chunk) => {
      const next = state.written + chunk.byteLength
      if (next > maxBytes) return Effect.fail(tooLarge())
      if (state.buffer === undefined)
        state.buffer = new Uint8Array(Math.min(maxBytes, Math.max(state.knownSize, next)))
      if (next > state.buffer.byteLength) {
        const grown = new Uint8Array(Math.min(maxBytes, Math.max(state.knownSize, next, state.buffer.byteLength * 2)))
        grown.set(state.buffer.subarray(0, state.written), 0)
        state.buffer = grown
      }
      state.buffer.set(chunk, state.written)
      state.written = next
      return Effect.void
    }),
  )
  if (state.buffer === undefined) return new Uint8Array(0)
  return state.written === state.buffer.byteLength ? state.buffer : state.buffer.slice(0, state.written)
})

export function notice(kind: "image" | "video", input: { id: string; state: string; body: string }) {
  return BackgroundResult.render(`kind="${kind}" id="${input.id}" state="${input.state}"`, input.body)
}

function acceptsImages(model: Model.Info) {
  return model.capabilities.input.some((item) => item.startsWith("image"))
}

function acceptsModality(model: Model.Info, modality: string) {
  return model.capabilities.input.some((item) => item === modality || item.startsWith(`${modality}/`))
}

function acceptsModalities(model: Model.Info, modalities: readonly string[]) {
  return modalities.every((modality) => acceptsModality(model, modality))
}
