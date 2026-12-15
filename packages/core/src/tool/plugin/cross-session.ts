export * as CrossSessionTools from "./cross-session.js"

import { Message, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { AbsolutePath } from "@opencode/schema/schema"
import { FSUtil } from "@opencode/util/fs-util"
import { Effect, Option, Schema } from "effect"
import { Agent } from "../../agent.js"
import { Config } from "../../config.js"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Flag } from "../../flag.js"
import { Location } from "../../location.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { SubagentDepth } from "../../session/subagent-depth.js"
import { toolFailure } from "../runtime.js"

/** Message metadata key naming the session a prompt was sent from. */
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
    const flags = yield* Flag.Service
    const models = yield* Model.Service
    const fs = yield* FSUtil.Service
    const environment = yield* Environment.Service
    const enabled = () => flags.current().session_tools.enabled

    // A prompt from another session reads like one from the user, so say where it came from and that it needs no reply.
    // https://github.com/anomalyco/opencode/pull/67208 (`metadata.origin`) replaces this note and key once it lands.
    const notice = (event: SessionHooks["context"]) =>
      Effect.sync(() => {
        if (!enabled()) return
        event.messages = event.messages.flatMap<SessionRequestMessage>((message) => {
          if (message.role !== "user") return [message]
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
    const metadata = (sessionID: Session.ID) => ({ [originKey]: { sessionID } })
    // A session whose whole subagent action is denied must not create a root session as a way around it.
    const cannotDelegate = (
      session: { readonly agent?: Agent.ID; readonly permissions?: Permission.Ruleset },
      agentID?: Agent.ID,
    ) =>
      Effect.gen(function* () {
        const agent = yield* agents.resolve(agentID ?? session.agent)
        return Permission.isActionDenied(
          "subagent",
          agent?.permissions ?? [{ action: "*", resource: "*", effect: "deny" }],
          session.permissions ?? [],
        )
      })

    yield* ctx.tool
      .transform((editor) => {
        // Sessions in other directories need the server's own filesystem, so workspace sandboxes never get these.
        if (!enabled() || !environment.local) return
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
              if (yield* cannotDelegate(from, context.agent))
                return yield* new ToolFailure({
                  message:
                    "This session can't start subagents, so it can't create another session to do that work. Do the work here.",
                })
              const directory = AbsolutePath.make(
                FileAccess.resolvePath(from.location.directory, input.directory?.trim() ?? "."),
              )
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
            "Send a user-requested instruction to another independent session, immediately or queued. Use only when the user asks for cross-session communication or it is necessary within an explicitly requested cross-session workflow. Do not use for subagent reporting, progress updates, or parent/child coordination; subagents return results through their normal final response.",
          input: PromptInput,
          output: Schema.Struct({ delivered: Schema.Boolean }),
          options: { namespace: "opencode.session", codemode: true },
          execute: (input, context) =>
            Effect.gen(function* () {
              const from = yield* caller(context.sessionID)
              const target = yield* sessions.get(input.sessionID)
              if (target.parentID !== undefined)
                return yield* new ToolFailure({
                  message: `Session ${target.id} is a subagent. Send it follow-ups with the subagent tool instead.`,
                })
              // A subagent reports to the sessions above it through its final response, not by prompting them.
              for (let id = from.parentID; id !== undefined; ) {
                if (id === target.id)
                  return yield* new ToolFailure({
                    message: `Session ${target.id} started this subagent. Put the result in your final response instead.`,
                  })
                id = Option.getOrUndefined(yield* Effect.option(sessions.get(id)))?.parentID
              }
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
