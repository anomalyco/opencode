export * as CrossSessionTools from "./cross-session.js"

import { Message, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { MessageOrigin } from "@opencode/schema/message-origin"
import { AbsolutePath } from "@opencode/schema/schema"
import { FSUtil } from "@opencode/util/fs-util"
import { Effect, Option, Schema } from "effect"
import { Agent } from "../../agent.js"
import { Config } from "../../config.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Location } from "../../location.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { toolFailure } from "../runtime.js"

/** The metadata key prompts sent from another session carried before `metadata.origin`, read only for old rows. */
export const originKey = "sessionOrigin"

const Origin = Schema.Struct({ [originKey]: Schema.Struct({ sessionID: Session.ID }) })
const NonEmpty = Schema.String.check(Schema.isMinLength(1))

const CreateInput = Schema.Struct({
  title: Schema.optionalKey(NonEmpty),
  directory: Schema.optionalKey(NonEmpty).annotate({
    description:
      "Existing directory for the new session, relative to this session's directory or absolute. Supports ~.",
  }),
  agent: Schema.optionalKey(NonEmpty),
  model: Schema.optionalKey(NonEmpty).annotate({
    description: 'Model reference: "providerID/modelID" or "providerID/modelID#variant". Defaults to this session\'s.',
  }),
  prompt: Schema.optionalKey(NonEmpty),
})

const PromptInput = Schema.Struct({
  sessionID: Session.ID,
  text: NonEmpty,
  queue: Schema.optionalKey(Schema.Boolean).annotate({ description: "Wait until the session's current work is done." }),
})

export const Plugin = {
  id: "opencode.tool.cross-session",
  effect: Effect.fn("CrossSessionTools.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const config = yield* Config.Service
    const models = yield* Model.Service
    const fs = yield* FSUtil.Service
    const access = yield* FileAccess.Service
    const permission = yield* Permission.Service
    const environment = yield* Environment.Service

    // New prompts carry `metadata.origin`, which the runner frames itself. Rows written before it only carry the legacy
    // key, so say where those came from and that they need no reply.
    const notice = (event: SessionHooks["context"]) =>
      Effect.sync(() => {
        event.messages = event.messages.flatMap<SessionRequestMessage>((message) => {
          if (message.role !== "user") return [message]
          if (MessageOrigin.parse(message.metadata?.[MessageOrigin.Key]) !== undefined) return [message]
          const origin = Schema.decodeUnknownOption(Origin)(message.metadata)
          if (Option.isNone(origin)) return [message]
          return [
            Message.user(
              `[From session ${origin.value[originKey].sessionID} — respond normally here, do not reply back unless asked]`,
            ),
            message,
          ]
        })
      })
    yield* ctx.session.hook("context", notice)
    yield* ctx.session.hook("compaction", notice)
    yield* ctx.session.hook("generate", notice)

    const caller = (sessionID: Session.ID) =>
      Effect.gen(function* () {
        const session = yield* sessions.get(sessionID)
        const limit = yield* SubagentDepth.reached(session, sessions, config)
        if (limit !== undefined)
          return yield* new ToolFailure({
            message: `Subagent depth limit reached (${limit}), so this session can't reach other sessions. Put the result in your final response instead.`,
          })
        return session
      })
    const metadata = (sessionID: Session.ID) => ({
      [MessageOrigin.Key]: { type: "session", sessionID } satisfies MessageOrigin.Session,
    })

    yield* ctx.tool
      .transform((editor) => {
        // Sessions in other directories need the server's own filesystem, so workspace sandboxes never get these.
        if (!environment.local) return
        editor.add({
          name: "create",
          description:
            "Create independent sessions in existing directories only when explicitly requested by the user. Use the built-in subagent tool for ordinary delegation; subagents return results through their normal final response, not session prompting tools.",
          input: CreateInput,
          output: Schema.Struct({ sessionID: Session.ID, directory: AbsolutePath }),
          options: { namespace: "opencode.session", codemode: { pinned: true } },
          execute: (input, context) =>
            Effect.gen(function* () {
              const from = yield* caller(context.sessionID)
              const directory = AbsolutePath.make(
                FileAccess.resolvePath(from.location.directory, input.directory?.trim() ?? "."),
              )
              // The destination becomes the new session's internal directory, so authorize leaving the project
              // before checking whether it exists. Project worktrees are exempt.
              const target = yield* access.resolve({
                path: directory,
                kind: "directory",
                base: { absolute: from.location.directory, environment: { id: environment.id } },
              })
              if (target.externalDirectory) {
                const worktrees = yield* ctx.worktree.list({ projectID: ctx.location.project.id })
                if (!worktrees.some((worktree) => FSUtil.contains(worktree.directory, directory)))
                  yield* access.authorizeExternal([target], context)
              }
              yield* permission.assert({
                action: "opencode_session_create",
                resources: [directory],
                save: ["*"],
                metadata: {
                  input: {
                    directory,
                    ...(input.title === undefined ? {} : { title: input.title }),
                    ...(input.agent === undefined ? {} : { agent: input.agent }),
                    ...(input.model === undefined ? {} : { model: input.model }),
                    ...(input.prompt === undefined ? {} : { prompt: input.prompt }),
                  },
                },
                ...Permission.invocation(context),
              })
              if (!(yield* fs.isDir(directory)))
                return yield* new ToolFailure({ message: `Directory does not exist: ${directory}` })
              const agent = yield* agents.resolve(input.agent)
              if (agent === undefined || agent.hidden || agent.mode === "subagent")
                return yield* new ToolFailure({ message: `Agent ${input.agent ?? "default"} can't run a session.` })
              const model =
                input.model === undefined
                  ? from.model
                  : yield* Model.resolveRef(models, input.model).pipe(
                      Effect.mapError((error) => new ToolFailure({ message: error.reason })),
                    )
              const session = yield* sessions.create({
                location: Location.Ref.make({ directory }),
                agent: agent.id,
                ...(input.title === undefined ? {} : { title: input.title }),
                ...(model === undefined ? {} : { model }),
                // A session with restricted permissions can't create an unrestricted one.
                ...(from.permissions === undefined ? {} : { permissions: from.permissions }),
              })
              if (input.prompt !== undefined)
                yield* sessions.prompt({ sessionID: session.id, text: input.prompt, metadata: metadata(from.id) })
              return {
                output: { sessionID: session.id, directory: session.location.directory },
                content: `Created session ${session.id} in ${session.location.directory}.${input.prompt === undefined ? "" : " Initial prompt delivered."}`,
              }
            }).pipe(Effect.mapError(toolFailure("Unable to create session"))),
        })
        editor.add({
          name: "prompt",
          description:
            "Send a user-requested instruction to another independent session, immediately or queued. Use only when the user asks for cross-session communication or it is necessary within an explicitly requested cross-session workflow.",
          input: PromptInput,
          output: Schema.Struct({ delivered: Schema.Boolean }),
          options: { namespace: "opencode.session", codemode: true },
          execute: (input, context) =>
            Effect.gen(function* () {
              const from = yield* caller(context.sessionID)
              const target = yield* sessions.get(input.sessionID)
              yield* permission.assert({
                action: "opencode_session_prompt",
                resources: [input.sessionID],
                save: ["*"],
                metadata: {
                  input: {
                    sessionID: input.sessionID,
                    text: input.text,
                  },
                },
                ...Permission.invocation(context),
              })
              yield* sessions.prompt({
                sessionID: target.id,
                text: input.text,
                delivery: input.queue ? "queue" : "steer",
                metadata: metadata(from.id),
              })
              return { output: { delivered: true }, content: `Prompt delivered to session ${target.id}.` }
            }).pipe(Effect.mapError(toolFailure(`Unable to prompt session ${input.sessionID}`))),
        })
      })
      .pipe(Effect.orDie)
  }),
}
