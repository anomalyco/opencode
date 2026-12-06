export * as ImageGenerateTool from "./image-generate.js"

import path from "path"
import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Identifier } from "@opencode/schema/identifier"
import { Global } from "@opencode/util/global"
import { Duration, Effect, Schema, Scope } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { toolFailure } from "../runtime.js"
import { MediaGenerate } from "./media-generate.js"
import { Config } from "../../config.js"
import { ConfigEntryObserver } from "../../config/plugin/entry-observer.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Generate } from "../../generate.js"
import { Job } from "../../job.js"
import { Mime } from "../../mime.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { collectBoundedResponseBody } from "../http-body.js"

export const name = "generate_image"
export const MAX_INPUT_BYTES = 20 * 1024 * 1024
const DOWNLOAD_TIMEOUT = Duration.seconds(30)
const GENERATE_TIMEOUT = Duration.minutes(30)

/** The completion notice for a background image job, tagged with its job ID like `<background-result kind="shell" id=…>` notices. */
export function notice(input: { id: string; state: string; body: string }) {
  return MediaGenerate.notice("image", input)
}
const INPUT_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif"]
const EXTENSIONS: Record<string, string> = {
  "image/png": ".png",
  "image/jpeg": ".jpg",
  "image/webp": ".webp",
  "image/gif": ".gif",
}

export const description = [
  "Generates a new image, or edits existing ones.",
  "Only call this when the user asks you to create or edit an image. If you think an image would help but the user didn't ask for one, ask them first instead of generating it.",
  "Images you pass are used as the source to edit, or as references for style and subject.",
  "Each call makes one image. For several images, call it once per image.",
  "It runs in the background: the call starts a job and returns right away, and you are notified automatically when the image is saved, with its path. Never poll, sleep, or check for the file while you wait.",
  "Don't repeat a request unless the user asks.",
].join("\n")

export const Input = Schema.Struct({
  prompt: Schema.String.check(Schema.isMinLength(1)).annotate({
    description:
      "What to create, or for edits, what to change. Be specific about subject, style, composition and any text that should appear in the image.",
  }),
  images: Schema.optionalKey(
    Schema.Array(Schema.String.check(Schema.isMinLength(1))).check(Schema.isMinLength(1), Schema.isMaxLength(8)),
  ).annotate({
    description:
      "Images to edit, or to use as references for style and subject when creating a new image, in order. Local file paths (relative to the session directory or absolute) or http(s) URLs.",
  }),
  model: Schema.optionalKey(Schema.String).annotate({
    description:
      'NEVER set this unless the user explicitly asks for a particular image model or variant. The value is written as "providerID/modelID", or "providerID/modelID#variant" to include a variant. Do not guess the ID: look it up with the models tool using type: "image", filtering to your own provider first.',
  }),
  path: Schema.optionalKey(Schema.String).annotate({
    description:
      "Where to save the image, relative to the session directory or absolute. The extension is replaced with the image's real format, and an existing file is overwritten. Defaults to a new file in the session's temp folder.",
  }),
})

export const Output = Schema.String

export const Plugin = {
  id: "opencode.tool.image-generate",
  effect: Effect.fn("ImageGenerateTool.Plugin")(function* (ctx: Context) {
    const access = yield* FileAccess.Service
    const environment = yield* Environment.Service
    const generate = yield* Generate.Service
    const global = yield* Global.Service
    const http = yield* HttpClient.HttpClient
    const config = yield* Config.Service
    const jobs = yield* Job.Service
    const scope = yield* Scope.Scope
    const sessions = yield* Session.Service
    const models = yield* Model.Service
    const permission = yield* Permission.Service

    const resolveModel = Effect.fn("ImageGenerateTool.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
      images: boolean,
    ) {
      const available = yield* models.available(["image"])
      if (!input) {
        // A configured default is a preference: when it can't serve this call, pick automatically and say so.
        const configured = MediaGenerate.configuredModel(imageGenerate(yield* config.entries()))
        const preferred = configured
          ? available.find((model) => model.providerID === configured.providerID && model.id === configured.model)
          : undefined
        const variantMissing =
          configured?.variant !== undefined &&
          preferred !== undefined &&
          !preferred.variants.some((variant) => variant.id === configured.variant)
        if (preferred && !variantMissing && (!images || acceptsImages(preferred)))
          return { model: preferred, variant: configured?.variant }
        const providerID = (yield* ctx.session.get({ sessionID })).model?.providerID
        const model = defaultModel(available, { providerID, images })
        if (!model)
          return yield* new ToolFailure({
            message: images
              ? "None of the available image models accept input images."
              : "No image model is available.",
          })
        if (!configured) return { model }
        const ref = `${configured.providerID}/${configured.model}${configured.variant ? `#${configured.variant}` : ""}`
        const reason = !preferred
          ? "isn't available"
          : variantMissing
            ? `has no variant "${configured.variant}"`
            : "doesn't accept input images"
        return { model, note: ` ${ref} ${reason}; used ${model.providerID}/${model.id}.` }
      }
      const ref = yield* MediaGenerate.parseModelRef(input, true)
      const model = yield* MediaGenerate.findModel(available, ref, "image")
      yield* MediaGenerate.validateModelVariant(model, ref)
      if (images && !acceptsImages(model)) {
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

    const readImage = Effect.fn("ImageGenerateTool.readImage")(function* (
      source: string,
      context: FileAccess.Invocation,
    ) {
      const loaded = /^https?:\/\//i.test(source)
        ? yield* Effect.gen(function* () {
            // Downloads follow the same rule as the webfetch tool, so denying web access also covers image URLs.
            yield* MediaGenerate.authorizeUrlFetch(permission, source, context)
            const bytes = yield* Effect.gen(function* () {
              const response = yield* http
                .execute(HttpClientRequest.get(source))
                .pipe(Effect.flatMap(HttpClientResponse.filterStatusOk))
              return yield* collectBoundedResponseBody(
                response,
                MAX_INPUT_BYTES,
                () => new ToolFailure({ message: `${source} is larger than 20 MiB.` }),
              )
            }).pipe(
              Effect.timeoutOrElse({
                duration: DOWNLOAD_TIMEOUT,
                orElse: () => Effect.fail(new ToolFailure({ message: `Timed out downloading ${source}.` })),
              }),
              Effect.mapError(toolFailure(`Unable to download ${source}`)),
            )
            return { bytes, name: path.basename(source) }
          })
        : yield* MediaGenerate.readLocalInput(access, source, context, MAX_INPUT_BYTES)
      const mime = Mime.detectMedia(loaded.bytes)
      if (!mime || !INPUT_TYPES.includes(mime))
        return yield* new ToolFailure({ message: `${source} is not a PNG, JPEG, WebP or GIF image.` })
      return { data: Buffer.from(loaded.bytes).toString("base64"), mime, name: loaded.name }
    })

    // On by default. `experimental.image_generate: false` is still honored for configs from when the tool was opt-in;
    // permissions are the supported way to turn it off. Internal plugins are not re-run on config changes, so reload the
    // tool transform instead.
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, ctx.tool.reload(), imageGenerate)

    // Registered only while an image model is available, re-evaluated whenever the catalog changes.
    const enabled = yield* MediaGenerate.observeModelAvailability(models, ctx, "image")

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled() || imageGenerate(loaded.entries) === false) return
        editor.add({
          name,
          options: { codemode: true },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const resolved = yield* resolveModel(input.model, context.sessionID, input.images !== undefined)
              const model = resolved.model
              const variant = resolved.variant
              const ref = `${model.providerID}/${model.id}${variant ? `#${variant}` : ""}`
              const target = input.path ? yield* access.resolve({ path: input.path, kind: "file" }) : undefined
              // The extension the image is saved with follows its real format, whatever the requested path ends in.
              const stem = target
                ? target.absolute.slice(
                    0,
                    target.absolute.length - target.environment.path.extname(target.absolute).length,
                  )
                : path.join(global.tmp, "images", context.sessionID, `image_${Identifier.create(false)}`)
              const base = target ? FileAccess.parent(target) : undefined
              const stemProbe =
                target && base ? yield* access.resolve({ path: `${stem}.png`, base, kind: "file" }) : undefined
              const files = target?.environment.files ?? environment.files

              const auth = { access, permission, context }
              yield* MediaGenerate.authorizeGeneration(auth, {
                action: name,
                model: ref,
                metadata: { ...input, model: ref },
                target,
                probe: stemProbe,
              })
              const images = input.images
                ? yield* Effect.forEach(input.images, (image) => readImage(image, context))
                : undefined

              // Everything that needs the user or can fail fast happened above; the paid call runs as a background job.
              const run = Effect.gen(function* () {
                const result = yield* generate
                  .image({
                    model: Model.Ref.make({
                      providerID: model.providerID,
                      id: model.id,
                      ...(variant ? { variant } : {}),
                    }),
                    prompt: input.prompt,
                    n: 1,
                    ...(images ? { images } : {}),
                  })
                  .pipe(
                    Effect.timeoutOrElse({
                      duration: GENERATE_TIMEOUT,
                      orElse: () => Effect.fail(new Error("Image generation timed out after 30 minutes.")),
                    }),
                  )
                const image = result.images[0]
                if (!image) return yield* Effect.fail(new Error(`${ref} returned no image.`))
                const bytes = Buffer.from(image.data, "base64")
                const mime = Mime.detectMedia(bytes)
                const file = stem + (EXTENSIONS[mime ?? "image/png"] ?? ".png")
                // The edit prompt covered the requested path. Re-check deny rules before writing once the background
                // call finishes, and ask before replacing a different existing file.
                const saved = target
                  ? yield* MediaGenerate.authorizeOutputWrite(
                      auth,
                      files,
                      file !== target.absolute && base
                        ? yield* access.resolve({ path: file, base, kind: "file" })
                        : target,
                      file !== target.absolute,
                    )
                  : file
                yield* files.write(saved, bytes)
                return `Image request finished. Saved image: ${saved} (${ref}).\nUse the read tool on this path to view the image.`
              }).pipe(
                // The job keeps this text, so a restart can still deliver the outcome.
                Effect.mapError((error) => new Error(`Image request failed for ${stem}: ${error.message}`)),
              )
              const id = `image_${Identifier.create(false)}`
              const notificationID = SessionMessage.ID.create()
              yield* jobs.start({
                id,
                notificationID,
                type: name,
                title: input.prompt,
                metadata: { sessionID: context.sessionID, path: stem, model: ref },
                recovery: { kind: "image", sessionID: context.sessionID, path: stem, model: ref },
                background: true,
                run,
              })
              yield* MediaGenerate.notifyJobDone({
                jobs,
                sessions,
                scope,
                kind: "image",
                id,
                notificationID,
                sessionID: context.sessionID,
                path: stem,
              })
              return {
                output: [
                  `Image job ${id} started in the background with ${ref}. It will be saved as ${stem} with the extension of its real format (.png, .jpg, .webp or .gif); the notice gives the exact path.${resolved.note ?? ""}`,
                  "You will be notified automatically when it finishes or fails.",
                  "DO NOT sleep, poll, check whether the file exists, or request the same image again while it runs.",
                  "Work on other tasks, or briefly tell the user what you started and end your response.",
                ].join("\n"),
                metadata: { path: stem, model: ref, jobID: id },
              }
            }).pipe(Effect.mapError(toolFailure("Unable to generate image"))),
        })
      })
      .pipe(Effect.orDie)
  }),
}

/** The newest image model from the session's provider, otherwise the newest available one. */
export function defaultModel(
  available: readonly Model.Info[],
  input: { readonly providerID?: string; readonly images: boolean },
) {
  const candidates = input.images ? available.filter(acceptsImages) : available
  return candidates.find((model) => model.providerID === input.providerID) ?? candidates[0]
}

const imageGenerate = MediaGenerate.experimentalField("image_generate")

function acceptsImages(model: Model.Info) {
  return model.capabilities.input.some((item) => item.startsWith("image"))
}
