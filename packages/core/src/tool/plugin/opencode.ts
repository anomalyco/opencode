export * as OpenCodeTools from "./opencode.js"

import { SystemPart, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Model } from "@opencode/schema/model"
import { AbsolutePath } from "@opencode/schema/schema"
import { Session } from "@opencode/schema/session"
import { FSUtil } from "@opencode/util/fs-util"
import { Effect, Schema } from "effect"
import { toolFailure } from "../runtime.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Git } from "../../git.js"
import { Permission } from "../../permission.js"
import { Worktree } from "../../worktree.js"
import { WorktreeStrategies } from "../../worktree/strategies.js"

export const RenameInput = Schema.Struct({
  sessionID: Schema.optionalKey(Session.ID).annotate({ description: "Omit to rename the current session." }),
  title: Schema.String.check(Schema.isMinLength(1)).annotate({ description: "New session title." }),
})

const RenameOutput = Schema.Struct({ sessionID: Session.ID, title: Schema.String })

export const MoveInput = Schema.Struct({
  sessionID: Schema.optionalKey(Session.ID).annotate({ description: "Omit to move the current session." }),
  directory: AbsolutePath.check(Schema.isMinLength(1)).annotate({
    description: "Destination directory, relative to the target session's directory or absolute. Supports ~.",
  }),
})

const MoveOutput = Schema.Struct({ sessionID: Session.ID, directory: AbsolutePath })

export const WorktreeCreateInput = Schema.Struct({
  name: Schema.Trim.check(Schema.isNonEmpty()).annotate({ description: "Worktree name." }),
})

export const WorktreeRemoveInput = Schema.Struct({
  directory: AbsolutePath.check(Schema.isMinLength(1)).annotate({
    description: "Absolute path of the worktree to remove.",
  }),
  force: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Discard modified and untracked files. Only set this when the user has confirmed forced removal.",
  }),
})

const WorktreeRemoveOutput = Schema.Struct({ directory: AbsolutePath, removed: Schema.Boolean })

export const ModelsInput = Schema.Struct({
  query: Schema.optionalKey(Schema.String).annotate({
    description: "Text to search for in model names and IDs.",
  }),
  provider: Schema.optionalKey(Schema.String).annotate({
    description: "Provider ID or name to filter by. Try your own provider first.",
  }),
  type: Schema.optionalKey(Schema.Literals(["chat", "image", "video"])).annotate({
    description: [
      'Which kind of model to list. Defaults to "chat".',
      '"chat": a language model (LLM). Powers sessions, agents and subagents, and can call tools.',
      '"image": generates or edits images from a prompt. It can\'t chat or call tools.',
      '"video": generates videos from a prompt. It can\'t chat or call tools.',
    ].join("\n"),
  }),
  all: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Include older versions of each model family. By default only the newest version is listed.",
  }),
  limit: Schema.optionalKey(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 100 }))).annotate({
    description: "Maximum number of models to return. Defaults to 20.",
  }),
  offset: Schema.optionalKey(Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))).annotate({
    description: "Number of models to skip, for paging through results.",
  }),
})

const ModelEntry = Schema.Struct({
  id: Schema.String.annotate({ description: "providerID/modelID" }),
  name: Schema.String,
  released: Model.Info.fields.time.fields.released.annotate({
    description: "Release date as a Unix timestamp in milliseconds, or 0 when unknown.",
  }),
  variants: Schema.Array(Model.VariantID),
  cost: Model.Info.fields.cost.annotate({ description: "Pricing in USD per million tokens." }),
  status: Model.Info.fields.status,
})

const ModelsOutput = Schema.Struct({
  total: Schema.Int.annotate({ description: "Number of matching models across all pages." }),
  next: Schema.NullOr(Schema.Int).annotate({ description: "Offset of the next page, or null on the last page." }),
  providers: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      name: Schema.String,
      models: Schema.Array(ModelEntry).annotate({ description: "Newest first." }),
    }),
  ).annotate({ description: "Matching models grouped by provider. Your own provider comes first." }),
})

export const Plugin = {
  id: "opencode.tools",
  effect: Effect.fn("OpenCodeTools.Plugin")(function* (ctx: Context) {
    const access = yield* FileAccess.Service
    const permission = yield* Permission.Service
    const environment = yield* Environment.Service
    const worktrees = yield* Worktree.Service
    const worktreeStrategies = yield* WorktreeStrategies.Service
    const hook = (event: SessionHooks["context"]) =>
      Effect.sync(() => {
        if (!environment.local) return
        const text =
          "execute" in event.tools
            ? "When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider using `execute` to call `tools.opencode.session.move` and make the worktree the session's working directory."
            : "opencode_session_move" in event.tools
              ? "When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider calling `opencode_session_move` to make the worktree the session's working directory."
              : undefined
        if (text) event.system.push(SystemPart.make(text))
      })
    yield* ctx.session.hook("context", hook)
    yield* ctx.session.hook("compaction", hook)
    yield* ctx.session.hook("generate", hook)
    yield* ctx.tool
      .transform((draft) => {
        draft.namespace({
          name: "opencode",
          description:
            "Tools for managing OpenCode itself, such as working with sessions and worktrees, searching the available models, and reading MCP resources.",
        })
        draft.add({
          name: "rename",
          description:
            "Rename a session, or omit sessionID to rename the current session. Use a short, specific title that summarizes the work being done.",
          input: RenameInput,
          output: RenameOutput,
          options: { namespace: "opencode.session", codemode: true },
          execute: (input, context) => {
            const sessionID = input.sessionID ?? context.sessionID
            const title = input.title.trim()
            if (!title) return Effect.fail(new ToolFailure({ message: "Session title must not be empty" }))
            return ctx.session.update({ sessionID, title }).pipe(
              Effect.as({
                output: { sessionID, title },
                content: `Renamed session ${sessionID} to ${title}.`,
              }),
              Effect.mapError((error) => new ToolFailure({ message: `Unable to rename session ${sessionID}`, error })),
            )
          },
        })
        // Worktrees and directory-based session moves require the server's local host filesystem,
        // so non-local environments (workspace sandboxes and bare runtimes) never register them.
        if (environment.local) {
          draft.add({
            name: "move",
            description:
              "Move a session to another directory, or omit sessionID to move the current session. The current session moves at the next safe boundary; do not run destination-dependent tools in the same execute call.",
            input: MoveInput,
            output: MoveOutput,
            options: { namespace: "opencode.session", codemode: { pinned: true } },
            execute: (input, context) =>
              Effect.gen(function* () {
                const sessionID = input.sessionID ?? context.sessionID
                const session = yield* ctx.session.get({ sessionID })
                // A workspace session's `workspaceID` is what confines its paths. Moving it would quietly
                // strip that and leave it resolving against this server's filesystem.
                if (session.location.workspaceID !== undefined)
                  return yield* new ToolFailure({
                    message: `Unable to move session ${sessionID}: a session in a workspace environment cannot change directories.`,
                  })
                const directory = AbsolutePath.make(
                  FileAccess.resolvePath(session.location.directory, input.directory.trim()),
                )
                // The destination becomes the session's internal directory, so leaving the project
                // needs the same approval as reaching outside it. The project's own worktrees don't.
                const target = yield* access.resolve({ path: directory, kind: "directory" })
                const worktrees = target.externalDirectory
                  ? yield* ctx.worktree.list({ projectID: ctx.location.project.id })
                  : []
                if (!worktrees.some((worktree) => FSUtil.contains(worktree.directory, directory)))
                  yield* access.authorizeExternal([target], context)
                yield* ctx.session.move({
                  sessionID,
                  directory,
                  delivery: "steer",
                })
                return {
                  output: { sessionID, directory },
                  content: `Moved session ${sessionID} to ${directory}.`,
                }
              }).pipe(Effect.mapError(toolFailure(`Unable to move session to ${input.directory}`))),
          })
          draft.add({
            name: "worktree_create",
            description: "Create a named worktree. Returns its directory.",
            input: WorktreeCreateInput,
            output: Worktree.Info,
            options: { namespace: "opencode", codemode: { pinned: true }, permission: "edit" },
            execute: (input, context) =>
              Effect.gen(function* () {
                // Creating a worktree writes a directory and registers it in .git/worktrees, so it requires
                // the same approval as editing files. The name may already be taken, so approve the
                // directory the create will actually use instead of the name that was asked for, and pin it:
                // a concurrent create taking it in between must not silently write an unapproved sibling.
                const request = { projectID: ctx.location.project.id, name: input.name }
                const destination = yield* worktrees.destination(request, worktreeStrategies)
                const target = yield* access.resolve({ path: destination, kind: "directory" })
                yield* permission.assert({
                  action: "edit",
                  resources: [target.resource],
                  save: [FileAccess.always(target)],
                  ...Permission.invocation(context),
                })
                const output = yield* ctx.worktree
                  .create(request, { exact: destination })
                  .pipe(
                    Effect.mapError(
                      (error) =>
                        new ToolFailure({
                          message:
                            error instanceof Worktree.DestinationTakenError
                              ? `Unable to create worktree ${input.name}: ${error.directory} was taken by another create after approval. Retry the tool call to approve the next free directory.`
                              : `Unable to create worktree ${input.name}`,
                          error,
                        }),
                    ),
                  )
                return { output, content: `Created worktree in ${output.directory}.` }
              }).pipe(Effect.mapError(toolFailure(`Unable to create worktree ${input.name}`))),
          })
          draft.add({
            name: "worktree_list",
            description: "List a repository's worktrees.",
            input: Schema.Struct({}),
            output: Schema.Struct({ worktrees: Worktree.List }),
            options: { namespace: "opencode", codemode: { pinned: true, idempotent: true } },
            execute: () =>
              ctx.worktree.list({ projectID: ctx.location.project.id }).pipe(
                Effect.map((worktrees) => ({ output: { worktrees } })),
                Effect.mapError((error) => new ToolFailure({ message: "Unable to list worktrees", error })),
              ),
          })
          draft.add({
            name: "worktree_remove",
            description:
              "Remove a worktree. The repository location selects configuration; directory identifies the worktree to remove.",
            input: WorktreeRemoveInput,
            output: WorktreeRemoveOutput,
            options: { namespace: "opencode", codemode: { pinned: true }, permission: "edit" },
            execute: (input, context) =>
              Effect.gen(function* () {
                // Removing a worktree deletes files, so it requires the same approval as editing them.
                const target = yield* access.resolve({ path: input.directory, kind: "directory" })
                yield* permission.assert({
                  action: "edit",
                  resources: [target.resource],
                  save: [FileAccess.always(target)],
                  ...Permission.invocation(context),
                })
                yield* ctx.worktree
                  .remove({
                    projectID: ctx.location.project.id,
                    directory: target.absolute,
                    force: input.force ?? false,
                  })
                  .pipe(Effect.mapError((error) => new ToolFailure({ message: removeFailure(target.absolute, error) })))
                return {
                  output: { directory: target.absolute, removed: true },
                  content: `Removed worktree ${target.absolute}.`,
                }
              }).pipe(Effect.mapError(toolFailure(`Unable to remove worktree ${input.directory}`))),
          })
        }
        draft.add({
          name: "models",
          description:
            "Search the models available to use. Use this to turn a model name the user mentions into an exact reference for a tool that takes a model. Check your own provider first. Prefer the standard offering unless the user explicitly requests another tier. Use the listed pricing to compare costs when available; missing pricing does not mean free.",
          input: ModelsInput,
          output: ModelsOutput,
          options: { namespace: "opencode", codemode: { idempotent: true } },
          execute: (input, context) =>
            Effect.gen(function* () {
              const offset = input.offset ?? 0
              const limit = input.limit ?? 20
              const own = (yield* ctx.session.get({ sessionID: context.sessionID })).model?.providerID
              const terms = input.query?.toLowerCase().split(/\s+/).filter(Boolean) ?? []
              const names = new Map((yield* ctx.provider.list()).data.map((provider) => [provider.id, provider.name]))
              const provider = input.provider?.toLowerCase()
              const matching = (yield* ctx.model.list({ types: [input.type ?? "chat"] })).data
                .filter(
                  (model) =>
                    provider === undefined ||
                    model.providerID.toLowerCase() === provider ||
                    names.get(model.providerID)?.toLowerCase() === provider,
                )
                .filter((model) => {
                  const text = `${model.providerID}/${model.id} ${model.name}`.toLowerCase()
                  return terms.every((term) => text.includes(term))
                })
                .toSorted(
                  (left, right) =>
                    Number(right.providerID === own) - Number(left.providerID === own) ||
                    left.providerID.localeCompare(right.providerID) ||
                    right.time.released - left.time.released,
                )
                // When browsing, hide older versions only: a family's same-day siblings, like free and paid offerings,
                // stay listed. A search lists every match, so a version the user names is never hidden.
                .filter((model, _, sorted) => {
                  if (input.all || terms.length > 0 || model.family === undefined) return true
                  const newest = sorted.find(
                    (other) => other.providerID === model.providerID && other.family === model.family,
                  )
                  return newest?.time.released === model.time.released
                })
              const page = matching.slice(offset, offset + limit)
              const providers = Array.from(new Set(page.map((model) => model.providerID))).map((id) => ({
                id,
                name: names.get(id) ?? id,
                models: page
                  .filter((model) => model.providerID === id)
                  .map((model) => ({
                    id: `${model.providerID}/${model.id}`,
                    name: model.name,
                    released: model.time.released,
                    variants: model.variants.map((variant) => variant.id),
                    cost: model.cost,
                    status: model.status,
                  })),
              }))
              return {
                output: {
                  providers,
                  total: matching.length,
                  next: offset + limit < matching.length ? offset + limit : null,
                },
              }
            }).pipe(Effect.mapError((error) => new ToolFailure({ message: "Unable to list models", error }))),
        })
      })
      .pipe(Effect.orDie)
  }),
}

// Worktree errors carry no model-facing message, and Git's own text suggests forcing removal.
function removeFailure(directory: string, error: unknown) {
  if (error instanceof Worktree.DirectoryUnavailableError)
    return `Unable to remove worktree ${directory}: the directory does not exist or is not a directory.`
  if (error instanceof Worktree.InvalidDirectoryError)
    return `Unable to remove ${directory}: it is not a worktree of this project. Use worktree_list to see the project's worktrees.`
  if (error instanceof Worktree.StrategyUnavailableError)
    return `Unable to remove worktree ${directory}: its worktree strategy ${error.strategy} is not available.`
  if ((error instanceof Git.WorktreeError || error instanceof Worktree.OperationError) && error.forceRequired)
    return `Unable to remove worktree ${directory}: it has modified or untracked files.`
  return `Unable to remove worktree ${directory}.`
}
