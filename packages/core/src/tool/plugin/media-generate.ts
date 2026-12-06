export * as MediaGenerate from "./media-generate.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Document, Entry } from "@opencode/schema/config"
import { Effect, Scope, Stream } from "effect"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Job } from "../../job.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { BackgroundResult } from "../../session/background-result.js"
import { SessionMessage } from "../../session/message.js"
import { SessionSchema } from "../../session/schema.js"

type Experimental = NonNullable<Document["info"]["experimental"]>

export interface InvocationAuth {
  readonly access: FileAccess.Interface
  readonly permission: Permission.Interface
  readonly context: FileAccess.Invocation
}

export function notice(kind: "image" | "video", input: { id: string; state: string; body: string }) {
  return BackgroundResult.render(`kind="${kind}" id="${input.id}" state="${input.state}"`, input.body)
}

/** Read per field so a later config that sets other experimental options doesn't hide this one. */
export function experimentalField<K extends keyof Experimental>(key: K) {
  return (entries: readonly Entry[]) =>
    entries.findLast(
      (entry): entry is Document => entry.type === "document" && entry.info.experimental?.[key] !== undefined,
    )?.info.experimental?.[key]
}

export function configuredModel<M>(value: boolean | { readonly model?: M } | undefined) {
  return typeof value === "object" ? value.model : undefined
}

export function parseModelRef(input: string, variants: boolean) {
  return Effect.try({
    try: () => Model.Ref.parse(input),
    catch: () =>
      new ToolFailure({
        message: variants
          ? `Invalid model "${input}". Use "providerID/modelID" or "providerID/modelID#variant".`
          : `Invalid model "${input}". Use "providerID/modelID".`,
      }),
  })
}

export function findModel(available: readonly Model.Info[], ref: Model.Ref, type: "image" | "video") {
  const model = available.find((item) => item.providerID === ref.providerID && item.id === ref.id)
  if (model !== undefined) return Effect.succeed(model)
  return Effect.fail(
    new ToolFailure({
      message: `Model "${ref.providerID}/${ref.id}" is not an available ${type} model. Use the models tool with type: "${type}" to see what is available.`,
    }),
  )
}

export function validateModelVariant(model: Model.Info, ref: Model.Ref) {
  if (ref.variant === undefined || model.variants.some((variant) => variant.id === ref.variant)) return Effect.void
  return Effect.fail(
    new ToolFailure({
      message:
        model.variants.length === 0
          ? `Model "${ref.providerID}/${ref.id}" has no variants. Omit the variant.`
          : `Variant "${ref.variant}" is not available for "${ref.providerID}/${ref.id}". Available: ${model.variants.map((variant) => variant.id).join(", ")}.`,
    }),
  )
}

/** Subscribes before the first read so a catalog update in between is not missed. */
export const observeModelAvailability = Effect.fnUntraced(function* (
  models: Model.Interface,
  ctx: Pick<Context, "event" | "tool">,
  type: Model.Type,
) {
  const wanted = models.available([type]).pipe(Effect.map((available) => available.length > 0))
  const state = { enabled: false }
  const refresh = wanted.pipe(
    Effect.flatMap((next) => {
      if (next === state.enabled) return Effect.void
      state.enabled = next
      return ctx.tool.reload()
    }),
  )
  yield* ctx.event.subscribe({ types: ["model.updated"] }).pipe(
    Stream.runForEach(() => refresh),
    Effect.forkScoped({ startImmediately: true }),
  )
  state.enabled = yield* wanted
  return () => state.enabled
})

export function authorizeUrlFetch(permission: Permission.Interface, url: string, context: FileAccess.Invocation) {
  return permission.assert({
    action: "webfetch",
    resources: [url],
    save: Permission.site(url),
    metadata: { url },
    ...Permission.invocation(context),
  })
}

export const readLocalInput = Effect.fnUntraced(function* (
  access: FileAccess.Interface,
  source: string,
  context: FileAccess.Invocation,
  maxBytes: number,
) {
  const target = yield* access.authorizeRead(source, context)
  const info = yield* target.environment.files
    .stat(target.absolute)
    .pipe(Effect.catchTag("Environment.NotFound", () => new ToolFailure({ message: `File not found: ${source}` })))
  if (info.size > maxBytes)
    return yield* new ToolFailure({ message: `${source} is larger than ${maxBytes / (1024 * 1024)} MiB.` })
  return {
    bytes: (yield* target.environment.files.read(target.absolute)).bytes,
    name: target.environment.path.basename(target.absolute),
  }
})

export const authorizeGeneration = Effect.fnUntraced(function* (
  auth: InvocationAuth,
  input: {
    action: string
    model: string
    metadata: Record<string, unknown>
    target?: FileAccess.Target
    probe?: FileAccess.Target
  },
) {
  yield* auth.permission.assert({
    action: input.action,
    resources: [input.model],
    save: ["*"],
    metadata: input.metadata,
    ...Permission.invocation(auth.context),
  })
  if (!input.target || !input.probe) return
  yield* auth.access.authorizeExternal([input.target, input.probe], auth.context)
  yield* auth.permission.assert({
    action: "edit",
    resources: [input.target.resource],
    save: [FileAccess.always(input.target)],
    ...Permission.invocation(auth.context),
  })
})

export const authorizeOutputWrite = Effect.fnUntraced(function* (
  auth: InvocationAuth & { readonly authorizedExternal?: ReadonlySet<string> },
  files: Environment.Files,
  actual: FileAccess.Target,
  checkReplace: boolean,
) {
  if (actual.externalDirectory) {
    const resource = actual.externalDirectory.resource
    yield* !auth.authorizedExternal || auth.authorizedExternal.has(resource)
      ? auth.permission.assertNotDenied({
          action: "external_directory",
          resources: [resource],
          ...Permission.invocation(auth.context),
        })
      : auth.access.authorizeExternal([actual], auth.context)
  }
  const replaces =
    checkReplace &&
    (yield* files.stat(actual.absolute).pipe(
      Effect.as(true),
      Effect.catchTag("Environment.NotFound", () => Effect.succeed(false)),
    ))
  const request = { action: "edit", resources: [actual.resource], ...Permission.invocation(auth.context) }
  yield* replaces
    ? auth.permission.assert({ ...request, save: [FileAccess.always(actual)] })
    : auth.permission.assertNotDenied(request)
  return actual.absolute
})

export function notifyJobDone(input: {
  readonly jobs: Job.Interface
  readonly sessions: Pick<Session.Interface, "synthetic">
  readonly scope: Scope.Scope
  readonly kind: "image" | "video"
  readonly id: string
  readonly notificationID: SessionMessage.ID
  readonly sessionID: SessionSchema.ID
  readonly path: string
}) {
  const label = input.kind === "image" ? "Image" : "Video"
  return Effect.gen(function* () {
    const info = (yield* input.jobs.wait({ id: input.id })).info
    if (!info || info.status === "running") return
    yield* input.sessions.synthetic({
      id: input.notificationID,
      sessionID: input.sessionID,
      description: `${label} generation`,
      text: notice(input.kind, {
        id: input.id,
        state: info.status,
        body:
          info.status === "completed"
            ? (info.output ?? "")
            : info.status === "error"
              ? (info.error ?? `${label} request failed for ${input.path}.`)
              : `${label} request for ${input.path} was cancelled.`,
      }),
      metadata: { source: `generate_${input.kind}`, jobID: input.id, state: info.status, path: input.path },
    })
    yield* input.jobs.completeBackground(input.notificationID)
  }).pipe(Effect.forkIn(input.scope, { startImmediately: true }))
}
