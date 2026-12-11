export * as VideoGenerateTool from "./video-generate.js"

import path from "path"
import { Media, ToolFailure, VideoAspectRatio } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Document, Entry } from "@opencode/schema/config"
import { type VideoCompleted, VideoID } from "@opencode/schema/generate"
import { Global } from "@opencode/util/global"
import { Effect, Schema, Scope, Stream } from "effect"
import { toolFailure } from "../runtime.js"
import { CodeModeGenerate } from "../../codemode/generate.js"
import { Config } from "../../config.js"
import { ConfigEntryObserver } from "../../config/plugin/entry-observer.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { BlobStore } from "../../blob-store.js"
import { Job } from "../../job.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { BackgroundResult } from "../../session/background-result.js"
import { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"
import { VideoGeneration } from "../../video-generation.js"

export const name = "generate_video"
export const MAX_INPUT_BYTES = 100 * 1024 * 1024
/** Bounds in-flight chunk reads to stay under workerd's 8 MiB link waiting limit and 128 MiB DO isolate heap. */
const READ_IN_FLIGHT = 4 * 1024 * 1024
const URL_TYPES: Record<string, string> = {
  mp4: "video/mp4",
  mov: "video/quicktime",
  webm: "video/webm",
  mp3: "audio/mpeg",
  wav: "audio/wav",
  m4a: "audio/mp4",
  ogg: "audio/ogg",
  flac: "audio/flac",
}

export const description = [
  "Generates a video from a prompt, optionally starting or ending on given images and guided by reference images, videos or audio.",
  "Only call this when the user asks for a video: videos are slow and expensive.",
  "It runs in the background, and you are notified with every saved file when it finishes. Never poll, sleep, or check for the file while you wait.",
].join("\n")

const source = Schema.String.check(Schema.isMinLength(1))

export const Input = Schema.Struct({
  prompt: Schema.String.check(Schema.isMinLength(1)).annotate({
    description:
      "What happens in the video. Describe the subject, action, camera movement, style and, when sound is on, any dialogue or sound.",
  }),
  start: Schema.optionalKey(source).annotate({
    description:
      "Image the video starts on exactly. A local file path (relative to the session directory or absolute) or an http(s) URL.",
  }),
  end: Schema.optionalKey(source).annotate({
    description: "Image the video ends on exactly. A local file path or an http(s) URL.",
  }),
  references: Schema.optionalKey(Schema.Array(source).check(Schema.isMinLength(1))).annotate({
    description:
      "Images, videos or audio that guide the subject, style, motion or voice without being shown as-is. Local file paths or http(s) URLs.",
  }),
  duration: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThan(0))).annotate({
    description: "Length in seconds.",
  }),
  aspect: Schema.optionalKey(Schema.String).annotate({
    description: 'Aspect ratio as "width:height", such as "16:9" or "9:16", or "auto" to follow the start image.',
  }),
  resolution: Schema.optionalKey(Schema.String).annotate({
    description: 'Output resolution, such as "480p", "720p", "1080p" or "4k".',
  }),
  sound: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Whether the video has generated sound. Unset uses the model's default.",
  }),
  model: Schema.optionalKey(Schema.String).annotate({
    description:
      'NEVER set this unless the user explicitly asks for a particular video model. The value is written as "providerID/modelID". Do not guess the ID: look it up with the models tool using type: "video", filtering to your own provider first.',
  }),
  path: Schema.optionalKey(Schema.String).annotate({
    description:
      "Where to save the video, relative to the session directory or absolute, usually ending in .mp4. An existing file is overwritten. Further videos from the same job go next to it with -1, -2, … before the extension. Defaults to a new file in the session's temp folder.",
  }),
})

export const Output = Schema.String

// What a Code Mode `generate.video()` call keeps across a suspend, to wait for its job and save it where it asked.
const ScriptVideo = Schema.Struct({
  id: VideoID,
  path: Schema.String,
  model: Schema.String,
  base: Schema.optionalKey(Environment.Place),
  authorizedExternal: Schema.Array(Schema.String),
})
const decodeScriptVideo = Schema.decodeUnknownEffect(ScriptVideo)

/** The completion notice for a background video job, tagged with its job ID like `<background-result kind="image" id=…>` notices. */
export function notice(input: { id: string; state: string; body: string }) {
  return BackgroundResult.render(`kind="video" id="${input.id}" state="${input.state}"`, input.body)
}

export interface TrackAuthorization {
  readonly access: FileAccess.Interface
  readonly permission: Permission.Interface
  readonly context: FileAccess.Invocation
  readonly base: Environment.Place
  readonly authorizedExternal: ReadonlySet<string>
}

/**
 * Copies a finished video job's files from the blob store into the workspace, streamed so a video is never held in
 * memory. With an authorization, each write is checked as the request's own was.
 */
export const saveVideos = Effect.fnUntraced(function* (input: {
  readonly blobs: BlobStore.Interface
  readonly files: Environment.Files
  readonly blobIDs: VideoCompleted["blobs"]
  readonly path: string
  readonly authorization?: TrackAuthorization
}) {
  const auth = input.authorization
  // The copy is a workspace write, streamed so a video is never held in memory.
  const files = yield* Effect.forEach(input.blobIDs, (blob, index) =>
    Effect.gen(function* () {
      const file = VideoGeneration.videoPath(input.path, index)
      const saved = auth
        ? yield* Effect.gen(function* () {
            const actual = yield* auth.access.resolve({
              path: file,
              base: auth.base,
              kind: "file",
            })
            if (actual.externalDirectory) {
              yield* auth.authorizedExternal.has(actual.externalDirectory.resource)
                ? auth.permission.assertNotDenied({
                    action: "external_directory",
                    resources: [actual.externalDirectory.resource],
                    ...Permission.invocation(auth.context),
                  })
                : auth.access.authorizeExternal([actual], auth.context)
            }
            const replaces =
              index > 0 &&
              (yield* input.files.stat(actual.absolute).pipe(
                Effect.as(true),
                Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
              ))
            const request = {
              action: "edit",
              resources: [actual.resource],
              ...Permission.invocation(auth.context),
            }
            yield* replaces
              ? auth.permission.assert({ ...request, save: [FileAccess.always(actual)] })
              : auth.permission.assertNotDenied(request)
            return actual.absolute
          })
        : file
      const content = yield* input.blobs.content(blob.id)
      yield* input.files.write(saved, new Uint8Array())
      yield* content.pipe(Stream.runForEach((chunk) => input.files.append(saved, chunk)))
      return saved
    }),
  )
  return files
})

/**
 * Wait for a video the server is generating, then copy each of its videos from the blob store into the workspace, as a
 * background Job that a restarted server can take over from the same recovery record.
 */
export const track = Effect.fnUntraced(function* (input: {
  readonly jobs: Job.Interface
  readonly sessions: Pick<Session.Interface, "synthetic">
  readonly videos: VideoGeneration.Interface
  readonly blobs: BlobStore.Interface
  readonly files: Environment.Files
  readonly scope: Scope.Scope
  readonly notificationID: SessionMessage.ID
  readonly sessionID: SessionSchema.ID
  readonly videoID: VideoID
  readonly path: string
  readonly title?: string
  readonly authorization?: TrackAuthorization
}) {
  const auth = input.authorization
  const cwd = auth ? yield* Environment.CurrentWorkingDirectory : undefined
  const run = Effect.gen(function* () {
    const job = yield* input.videos.wait(input.videoID)
    if (job.status === "error") return yield* Effect.fail(new Error(job.error))
    const files = yield* saveVideos({ ...input, blobIDs: job.blobs })
    return files.length === 1
      ? `Video request finished. Saved video: ${files[0]}.`
      : `Video request finished. Saved ${files.length} videos: ${files.join(", ")}.`
  }).pipe(
    // The job keeps this text, so a restart can still deliver the outcome.
    Effect.mapError((error) => new Error(`Video request failed for ${input.path}: ${error.message}`)),
  )
  yield* input.jobs.start({
    id: input.videoID,
    notificationID: input.notificationID,
    type: name,
    title: input.title ?? input.path,
    metadata: { sessionID: input.sessionID, path: input.path },
    recovery: {
      kind: "video",
      sessionID: input.sessionID,
      path: input.path,
      videoID: input.videoID,
      ...(auth
        ? {
            target: {
              base: auth.base,
              ...(cwd ? { cwd: { absolute: cwd.absolute, environment: { id: cwd.environment.id } } } : {}),
              agent: auth.context.agent,
              messageID: auth.context.messageID,
              callID: auth.context.id,
              authorizedExternal: [...auth.authorizedExternal],
            },
          }
        : {}),
    },
    background: true,
    run,
    cancel: input.videos.cancel(input.videoID).pipe(Effect.ignore),
  })
  yield* Effect.gen(function* () {
    const info = (yield* input.jobs.wait({ id: input.videoID })).info
    if (!info || info.status === "running") return
    yield* input.sessions.synthetic({
      id: input.notificationID,
      sessionID: input.sessionID,
      description: "Video generation",
      text: notice({
        id: input.videoID,
        state: info.status,
        body:
          info.status === "completed"
            ? (info.output ?? "")
            : info.status === "error"
              ? (info.error ?? `Video request failed for ${input.path}.`)
              : `Video request for ${input.path} was cancelled.`,
      }),
      metadata: { source: name, jobID: input.videoID, state: info.status, path: input.path },
    })
    yield* input.jobs.completeBackground(input.notificationID)
  }).pipe(Effect.forkIn(input.scope, { startImmediately: true }))
})

export const Plugin = {
  id: "opencode.tool.video-generate",
  effect: Effect.fn("VideoGenerateTool.Plugin")(function* (ctx: Context) {
    const access = yield* FileAccess.Service
    const environment = yield* Environment.Service
    const videos = yield* VideoGeneration.Service
    const blobs = yield* BlobStore.Service
    const global = yield* Global.Service
    const jobs = yield* Job.Service
    const scope = yield* Scope.Scope
    const sessions = yield* Session.Service
    const models = yield* Model.Service
    const permission = yield* Permission.Service
    const config = yield* Config.Service

    const resolveModel = Effect.fn("VideoGenerateTool.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
    ) {
      const available = yield* models.available(["video"])
      if (!input) {
        // A configured default that isn't available falls back to the automatic pick.
        const configured = configuredModel(yield* config.entries())
        const providerID = (yield* ctx.session.get({ sessionID })).model?.providerID
        const model =
          (configured &&
            available.find((model) => model.providerID === configured.providerID && model.id === configured.model)) ??
          available.find((model) => model.providerID === providerID) ??
          available[0]
        if (!model) return yield* new ToolFailure({ message: "No video model is available." })
        return model
      }
      const ref = yield* Effect.try({
        try: () => Model.Ref.parse(input),
        catch: () => new ToolFailure({ message: `Invalid model "${input}". Use "providerID/modelID".` }),
      })
      const model = available.find((model) => model.providerID === ref.providerID && model.id === ref.id)
      if (model === undefined)
        return yield* new ToolFailure({
          message: `Model "${ref.providerID}/${ref.id}" is not an available video model. Use the models tool with type: "video" to see what is available.`,
        })
      return model
    })

    // URLs go to the provider as they are, which most video APIs prefer; local files are read and sent inline.
    const readMedia = Effect.fn("VideoGenerateTool.readMedia")(function* (
      value: string,
      context: FileAccess.Invocation,
      kinds: readonly Media.Kind[],
    ) {
      const asset = /^https?:\/\//i.test(value)
        ? yield* Effect.gen(function* () {
            // The provider fetches the URL, but the agent chose it, so the webfetch rule still applies.
            yield* permission.assert({
              action: "webfetch",
              resources: [value],
              save: Permission.site(value),
              metadata: { url: value },
              ...Permission.invocation(context),
            })
            return Media.url(value, { mediaType: urlType(value) })
          })
        : yield* Effect.gen(function* () {
            const target = yield* access.authorizeRead(value, context)
            const bytes = yield* readMediaBytes(target.environment.files, target.absolute, value)
            const mime = Media.detectMediaType(bytes)
            if (mime === undefined)
              return yield* new ToolFailure({ message: `${value} is not a supported image, video or audio file.` })
            return Media.bytes(bytes, mime)
          })
      // A URL without a known extension has no type yet; the provider checks it.
      if (asset.kind !== "other" && !kinds.includes(asset.kind))
        return yield* new ToolFailure({
          message: `${value} must be ${kinds.join(", ").replace(/, (\w+)$/, " or $1")}.`,
        })
      return asset
    })

    // Frames are images; `Media.image` keeps a URL whose type it can't tell for the provider to check.
    const readFrame = (value: string, context: FileAccess.Invocation) =>
      readMedia(value, context, ["image"]).pipe(
        Effect.flatMap((asset) =>
          Effect.try({
            try: () => Media.image(asset),
            catch: () => new ToolFailure({ message: `${value} must be image.` }),
          }),
        ),
      )

    // On by default, like image generation: `experimental.video_generate: false` is honored, but permissions are the
    // supported way to turn it off. Internal plugins are not re-run on config changes, so reload the tool transform instead.
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, ctx.tool.reload(), videoGenerate)

    // Registered only while a video model is available, re-evaluated whenever the catalog changes.
    const wanted = models.available(["video"]).pipe(Effect.map((available) => available.length > 0))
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

    // Resolves the model and target, asks for everything the request needs and submits it; the wait runs after.
    const prepare = Effect.fn("VideoGenerateTool.prepare")(function* (
      input: typeof Input.Type,
      context: FileAccess.Invocation,
    ) {
      const model = yield* resolveModel(input.model, context.sessionID)
      const ref = `${model.providerID}/${model.id}`
      if (input.aspect !== undefined && !Schema.is(VideoAspectRatio)(input.aspect))
        return yield* new ToolFailure({
          message: `Invalid aspect "${input.aspect}". Use "width:height", such as "16:9", or "auto".`,
        })
      const aspect = input.aspect
      const target = input.path ? yield* access.resolve({ path: input.path, kind: "file" }) : undefined
      const base = target ? FileAccess.parent(target) : undefined
      const sibling =
        target && base
          ? yield* access.resolve({
              path: VideoGeneration.videoPath(target.absolute, 1),
              base,
              kind: "file",
            })
          : undefined

      yield* permission.assert({
        action: name,
        resources: [ref],
        save: ["*"],
        metadata: { ...input, model: ref },
        ...Permission.invocation(context),
      })
      if (target && sibling) {
        yield* access.authorizeExternal([target, sibling], context)
        yield* permission.assert({
          action: "edit",
          resources: [target.resource],
          save: [FileAccess.always(target)],
          ...Permission.invocation(context),
        })
      }
      const start = input.start ? yield* readFrame(input.start, context) : undefined
      const end = input.end ? yield* readFrame(input.end, context) : undefined
      const references = input.references
        ? yield* Effect.forEach(input.references, (reference) =>
            readMedia(reference, context, ["image", "video", "audio"]),
          )
        : undefined

      // Submitting runs in the foreground so a rejected request fails the call; the wait runs as a job.
      const started = yield* videos.start(
        {
          model: Model.Ref.make({ providerID: model.providerID, id: model.id }),
          prompt: input.prompt,
          start,
          end,
          references,
          duration: input.duration,
          aspect,
          resolution: input.resolution,
          sound: input.sound,
        },
        {
          location: (yield* sessions.get(context.sessionID)).location,
          sessionID: context.sessionID,
          ...(target ? { name: target.environment.path.basename(target.absolute) } : {}),
        },
      )
      const id = started.id
      const file = target?.absolute ?? path.join(global.tmp, "videos", context.sessionID, `${id}.mp4`)
      return {
        id,
        file,
        ref,
        files: target?.environment.files ?? environment.files,
        ...(target && sibling && base
          ? {
              authorization: {
                access,
                permission,
                context,
                base,
                authorizedExternal: new Set(FileAccess.externalDirectoryRequest([target, sibling])?.resources),
              },
            }
          : {}),
      }
    })

    if (yield* CodeModeGenerate.enabled) {
      const generators = yield* CodeModeGenerate.Service
      yield* generators.register("video", {
        permission: name,
        models: (sessionID) =>
          Effect.gen(function* () {
            if (videoGenerate(loaded.entries) === false) return []
            const available = yield* models.available(["video"])
            const preferred = yield* resolveModel(undefined, sessionID).pipe(Effect.orElseSucceed(() => undefined))
            return [...(preferred ? [preferred] : []), ...available.filter((model) => model !== preferred)].map(
              (model) => ({
                id: `${model.providerID}/${model.id}`,
                name: model.name,
                accepts: model.capabilities.input.filter((item) => item !== "text"),
                variants: model.variants.map((variant) => variant.id),
              }),
            )
          }),
        start: (input, execution) =>
          Effect.gen(function* () {
            if (videoGenerate(loaded.entries) === false)
              return yield* new ToolFailure({ message: "Video generation is turned off." })
            const { image, ...rest } = input
            const prepared = yield* prepare({ ...rest, ...(image === undefined ? {} : { start: image }) }, execution)
            return {
              id: prepared.id,
              path: prepared.file,
              model: prepared.ref,
              ...(prepared.authorization ? { base: prepared.authorization.base } : {}),
              authorizedExternal: [...(prepared.authorization?.authorizedExternal ?? [])],
            }
          }).pipe(Effect.mapError(toolFailure("Unable to generate video"))),
        wait: (raw, execution) =>
          Effect.gen(function* () {
            const data = yield* decodeScriptVideo(raw)
            const job = yield* videos.wait(data.id)
            if (job.status === "error") return yield* Effect.fail(new Error(job.error))
            const target = data.base
              ? yield* access.resolve({ path: data.path, base: data.base, kind: "file" })
              : undefined
            const files = yield* saveVideos({
              blobs,
              files: target?.environment.files ?? environment.files,
              blobIDs: job.blobs,
              path: data.path,
              ...(data.base
                ? {
                    authorization: {
                      access,
                      permission,
                      context: execution,
                      base: data.base,
                      authorizedExternal: new Set(data.authorizedExternal),
                    },
                  }
                : {}),
            })
            return { path: files[0]!, ...(files.length > 1 ? { paths: files } : {}), model: data.model }
          }).pipe(Effect.mapError(toolFailure("Unable to generate video"))),
        cancel: (raw) =>
          decodeScriptVideo(raw).pipe(
            Effect.flatMap((data) => videos.cancel(data.id)),
            Effect.ignore,
          ),
      })
    }

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled || videoGenerate(loaded.entries) === false) return
        editor.add({
          name,
          options: { codemode: true },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const prepared = yield* prepare(input, context)
              yield* track({
                jobs,
                sessions,
                videos,
                blobs,
                files: prepared.files,
                scope,
                notificationID: SessionMessage.ID.create(),
                sessionID: context.sessionID,
                videoID: prepared.id,
                path: prepared.file,
                title: input.prompt,
                ...(prepared.authorization ? { authorization: prepared.authorization } : {}),
              })
              return {
                output: [
                  // The model is named only when the tool picked it.
                  `Video job ${prepared.id} started in the background${input.model ? "" : ` with ${prepared.ref}`}. It will be saved to ${prepared.file}; if the model returns more than one video, the others are saved next to it with -1, -2, … added to the name.`,
                  "You will be notified automatically when it finishes or fails. Videos usually take a few minutes.",
                  "DO NOT sleep, poll, check whether the file exists, or request the same video again while it runs.",
                  "Work on other tasks, or briefly tell the user what you started and end your response.",
                ].join("\n"),
                metadata: { path: prepared.file, model: prepared.ref, jobID: prepared.id },
              }
            }).pipe(Effect.mapError(toolFailure("Unable to generate video"))),
        })
      })
      .pipe(Effect.orDie)
  }),
}

// Stream local media inputs in bounded chunks into a single pre-sized buffer so large files over remote machine links
// never materialize a whole-file base64 JSON message on the heap.
const readMediaBytes = Effect.fn("VideoGenerateTool.readMediaBytes")(function* (
  files: Environment.Files,
  absolute: string,
  value: string,
) {
  const info = yield* files
    .stat(absolute)
    .pipe(Effect.catchTag("Environment.NotFound", () => new ToolFailure({ message: `File not found: ${value}` })))
  const tooLarge = () => new ToolFailure({ message: `${value} is larger than 100 MiB.` })
  if (info.type !== "symlink" && info.size > MAX_INPUT_BYTES) return yield* tooLarge()
  const state: { buffer?: Uint8Array; knownSize: number; written: number } = {
    knownSize: info.type === "symlink" ? 0 : info.size,
    written: 0,
  }
  yield* Environment.readAhead(
    { offset: 0, bytesToRead: MAX_INPUT_BYTES + 1 },
    (offset, length) =>
      files.read(absolute, { offset, length }).pipe(
        Effect.catchTag("Environment.NotFound", () => new ToolFailure({ message: `File not found: ${value}` })),
        Effect.flatMap((result) => {
          if (result.info.size > MAX_INPUT_BYTES) return Effect.fail(tooLarge())
          state.knownSize = result.info.size
          return Effect.succeed(result.bytes)
        }),
      ),
    READ_IN_FLIGHT,
  ).pipe(
    Stream.runForEach((chunk) => {
      const next = state.written + chunk.byteLength
      if (next > MAX_INPUT_BYTES) return Effect.fail(tooLarge())
      if (state.buffer === undefined)
        state.buffer = new Uint8Array(Math.min(MAX_INPUT_BYTES, Math.max(state.knownSize, next)))
      if (next > state.buffer.byteLength) {
        const grown = new Uint8Array(
          Math.min(MAX_INPUT_BYTES, Math.max(state.knownSize, next, state.buffer.byteLength * 2)),
        )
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

// Read per field so a later config that sets other experimental options doesn't hide this one.
function videoGenerate(entries: readonly Entry[]) {
  return entries.findLast(
    (entry): entry is Document => entry.type === "document" && entry.info.experimental?.video_generate !== undefined,
  )?.info.experimental?.video_generate
}

function configuredModel(entries: readonly Entry[]) {
  const value = videoGenerate(entries)
  return typeof value === "object" ? value.model : undefined
}

function urlType(url: string) {
  const extension = /\.([a-z0-9]+)(?:[?#]|$)/i.exec(url)?.[1]?.toLowerCase()
  return extension === undefined ? undefined : URL_TYPES[extension]
}
