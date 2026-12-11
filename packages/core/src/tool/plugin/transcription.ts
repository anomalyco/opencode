export * as TranscriptionPlugin from "./transcription.js"

import { Media, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { toolFailure } from "../runtime.js"
import { CodeModeGenerate } from "../../codemode/generate.js"
import { FileAccess } from "../../file-access.js"
import { Generate } from "../../generate.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { SessionSchema } from "../../session/schema.js"

/** The permission action a deny rule turns transcription off with. */
export const name = "transcribe"
export const MAX_INPUT_BYTES = 100 * 1024 * 1024

/** Code Mode's `generate.transcription()`, which has no tool of its own. */
export const Plugin = {
  id: "opencode.codemode.transcription",
  effect: Effect.fn("TranscriptionPlugin")(function* (ctx: Context) {
    if (!(yield* CodeModeGenerate.enabled)) return
    const access = yield* FileAccess.Service
    const generate = yield* Generate.Service
    const models = yield* Model.Service
    const permission = yield* Permission.Service
    const generators = yield* CodeModeGenerate.Service

    // The session's provider's newest model, otherwise the newest available one.
    const resolveModel = Effect.fn("TranscriptionPlugin.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
    ) {
      const available = yield* models.available(["transcription"])
      if (!input) {
        const providerID = (yield* ctx.session.get({ sessionID })).model?.providerID
        const model = available.find((model) => model.providerID === providerID) ?? available[0]
        if (!model) return yield* new ToolFailure({ message: "No transcription model is available." })
        return model
      }
      const ref = yield* Effect.try({
        try: () => Model.Ref.parse(input),
        catch: () => new ToolFailure({ message: `Invalid model "${input}". Use "providerID/modelID".` }),
      })
      const model = available.find((model) => model.providerID === ref.providerID && model.id === ref.id)
      if (model === undefined)
        return yield* new ToolFailure({
          message: `Model "${ref.providerID}/${ref.id}" is not an available transcription model. See generate.models("transcription").`,
        })
      return model
    })

    const readAudio = Effect.fn("TranscriptionPlugin.readAudio")(function* (
      source: string,
      context: FileAccess.Invocation,
    ) {
      const target = yield* access.authorizeRead(source, context)
      const info = yield* target.environment.files
        .stat(target.absolute)
        .pipe(Effect.catchTag("Environment.NotFound", () => new ToolFailure({ message: `File not found: ${source}` })))
      if (info.size > MAX_INPUT_BYTES) return yield* new ToolFailure({ message: `${source} is larger than 100 MiB.` })
      const bytes = (yield* target.environment.files.read(target.absolute)).bytes
      const mime = Media.detectMediaType(bytes)
      if (mime === undefined || !/^(audio|video)\//.test(mime))
        return yield* new ToolFailure({ message: `${source} is not an audio or video file.` })
      return Media.bytes(bytes, mime)
    })

    // The transcript is written as generated files are: the path is approved for editing, then written as is.
    const save = Effect.fn("TranscriptionPlugin.save")(function* (
      file: string,
      text: string,
      context: FileAccess.Invocation,
    ) {
      const target = yield* access.resolve({ path: file, kind: "file" })
      yield* access.authorizeExternal([target], context)
      yield* permission.assert({
        action: "edit",
        resources: [target.resource],
        save: [FileAccess.always(target)],
        ...Permission.invocation(context),
      })
      yield* target.environment.files.write(target.absolute, new TextEncoder().encode(text))
      return target.absolute
    })

    yield* generators.register("transcription", {
      permission: name,
      models: (sessionID) =>
        Effect.gen(function* () {
          const available = yield* models.available(["transcription"])
          const preferred = yield* resolveModel(undefined, sessionID).pipe(Effect.orElseSucceed(() => undefined))
          return [...(preferred ? [preferred] : []), ...available.filter((model) => model !== preferred)].map(
            (model) => ({
              id: `${model.providerID}/${model.id}`,
              name: model.name,
              accepts: model.capabilities.input.filter((item) => item !== "audio"),
              variants: model.variants.map((variant) => variant.id),
            }),
          )
        }),
      run: (input, execution) =>
        Effect.gen(function* () {
          const model = yield* resolveModel(input.model, execution.sessionID)
          const ref = `${model.providerID}/${model.id}`
          yield* permission.assertNotDenied({ action: name, resources: [ref], ...Permission.invocation(execution) })
          const audio = yield* readAudio(input.audio, execution)
          const result = yield* generate.transcription({
            model: Model.Ref.make({ providerID: model.providerID, id: model.id }),
            audio,
            ...(input.language === undefined ? {} : { language: input.language }),
            ...(input.prompt === undefined ? {} : { prompt: input.prompt }),
          })
          const saved = input.path ? yield* save(input.path, result.text, execution) : undefined
          return {
            text: result.text,
            model: ref,
            ...(saved ? { path: saved } : {}),
            ...(result.language === undefined ? {} : { language: result.language }),
          }
        }).pipe(Effect.mapError(toolFailure("Unable to transcribe"))),
    })
  }),
}
