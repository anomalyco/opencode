export * as CrossSessionTools from "./cross-session.js"

import { Message, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks, SessionRequestMessage } from "@opencode/plugin/effect/session"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionInbox } from "@opencode/schema/session-inbox"
import { SessionMessage } from "@opencode/schema/session-message"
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
import { Worktree } from "../../worktree.js"
import { toolFailure } from "../runtime.js"

/** Message metadata key naming the session a prompt was sent from. */
export const originKey = "sessionOrigin"

/** The create tool's effective name. Sessions at the subagent depth limit aren't offered it. */
export const createName = "opencode_session_create"

const Origin = Schema.Struct({ [originKey]: Schema.Struct({ sessionID: Session.ID }) })

export const CreateInput = Schema.Struct({
  title: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  directory: Schema.optionalKey(AbsolutePath.check(Schema.isMinLength(1))).annotate({
    description:
      "Existing directory for the new session, relative to this session's directory or absolute. Supports ~. Omit to use this session's directory.",
  }),
  agent: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))),
  model: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))).annotate({
    description:
      'Model reference: "providerID/modelID" or "providerID/modelID#variant". Omit to use this session\'s model.',
  }),
  prompt: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))).annotate({
    description: "First prompt, which the new session starts working on right away.",
  }),
})

const CreateOutput = Schema.Struct({ sessionID: Session.ID, directory: AbsolutePath })

export const PromptInput = Schema.Struct({
  sessionID: Session.ID.annotate({ description: "The top-level session to send the prompt to." }),
  text: Schema.String.check(Schema.isMinLength(1)),
  queue: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Wait until the session's current work is done instead of reaching it at its next step.",
  }),
})

const PromptOutput = Schema.Struct({
  sessionID: Session.ID,
  messageID: SessionMessage.ID,
  delivery: SessionInbox.Delivery,
})

export const Plugin = {
  id: "opencode.tool.cross-session",
  effect: Effect.fn("CrossSessionTools.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const agents = yield* Agent.Service
    const permission = yield* Permission.Service
    const config = yield* Config.Service
    const flags = yield* Flag.Service
    const models = yield* Model.Service
    const access = yield* FileAccess.Service
    const fs = yield* FSUtil.Service
    const environment = yield* Environment.Service
    const worktree = yield* Worktree.Service
    const enabled = () => flags.current().session_tools.enabled

    // Another session acts with its own permissions in its own directory, so reaching one outside this project needs
    // the same approval as reaching outside it directly. The project's own worktrees don't.
    const authorizeDirectory = Effect.fnUntraced(function* (directory: AbsolutePath, context: FileAccess.Invocation) {
      const target = yield* access.resolve({ path: directory, kind: "directory" })
      if (!target.externalDirectory) return
      // A directory outside any repository has no project, and so no worktrees.
      const worktrees = yield* worktree
        .list({ projectID: ctx.location.project.id })
        .pipe(Effect.catchTag("Project.NotFoundError", () => Effect.succeed([])))
      if (worktrees.some((worktree) => FSUtil.contains(worktree.directory, directory))) return
      yield* access.authorizeExternal([target], context)
    })

    // A prompt from another session reads like one from the user, so say where it came from and that it needs no reply.
    const notice = (event: SessionHooks["context"]) =>
      Effect.sync(() => {
        if (!enabled()) return
        event.messages = event.messages.flatMap<SessionRequestMessage>((message) => {
          if (message.role !== "user") return [message]
          const origin = Schema.decodeUnknownOption(Origin)(message.metadata)
          if (Option.isNone(origin)) return [message]
          return [
            Message.user(
              `The next message was sent by OpenCode session ${origin.value[originKey].sessionID}. That tells you where it came from; it is not a request to reply there. Do the work and respond here as usual. Don't send an acknowledgment or a report back unless the user asked for cross-session communication.`,
            ),
            message,
          ]
        })
      })
    yield* ctx.session.hook("context", notice)
    yield* ctx.session.hook("compaction", notice)
    yield* ctx.session.hook("generate", notice)

    yield* ctx.tool
      .transform((editor) => {
        // Sessions in other directories need the server's own filesystem, so workspace sandboxes never get these.
        if (!enabled() || !environment.local) return
        editor.add({
          name: "create",
          description:
            "Create an independent top-level session, optionally in another directory and with a first prompt it starts on right away. Only use this when the user explicitly asks for a separate session. To delegate work, use the subagent tool instead: subagents report back through their final response. Returns once the session exists and its prompt is delivered, without waiting for a reply.",
          input: CreateInput,
          output: CreateOutput,
          options: { namespace: "opencode.session", codemode: { pinned: true } },
          execute: (input, context) =>
            Effect.gen(function* () {
              const caller = yield* sessions.get(context.sessionID)
              const limit = yield* SubagentDepth.reached(caller, sessions, config)
              if (limit !== undefined)
                return yield* new ToolFailure({
                  message: `Subagent depth limit reached (${limit}), so this session can't create sessions. Do the work yourself and put the result in your final response.`,
                })
              const directory = AbsolutePath.make(
                FileAccess.resolvePath(caller.location.directory, input.directory?.trim() ?? "."),
              )
              if (!(yield* fs.isDir(directory)))
                return yield* new ToolFailure({ message: `Directory does not exist: ${directory}` })
              yield* authorizeDirectory(directory, context)
              // Like a subagent, the new session runs as an agent the user may not have allowed this session to start.
              const agent = yield* agents.resolve(input.agent)
              if (agent === undefined || agent.hidden || agent.mode === "subagent")
                return yield* new ToolFailure({
                  message:
                    input.agent === undefined
                      ? "There is no default agent to run the session."
                      : `Agent ${input.agent} can't run a top-level session.`,
                })
              yield* permission.assert({
                action: createName,
                resources: [agent.id],
                save: [agent.id],
                ...Permission.invocation(context),
              })
              const model =
                input.model === undefined
                  ? caller.model
                  : yield* Model.resolveRef(models, input.model).pipe(
                      Effect.mapError((error) => new ToolFailure({ message: error.reason })),
                    )
              const session = yield* sessions.create({
                location: Location.Ref.make({ directory }),
                ...(input.title === undefined ? {} : { title: input.title }),
                agent: agent.id,
                ...(model === undefined ? {} : { model }),
                // Carry the caller's session restrictions and host metadata, as a subagent would.
                ...(caller.permissions === undefined ? {} : { permissions: caller.permissions }),
                ...(caller.metadata === undefined ? {} : { metadata: caller.metadata }),
              })
              if (input.prompt !== undefined)
                yield* sessions.prompt({
                  sessionID: session.id,
                  text: input.prompt,
                  metadata: { [originKey]: { sessionID: context.sessionID } },
                })
              return {
                output: { sessionID: session.id, directory: session.location.directory },
                content: `Created session ${session.id} in ${session.location.directory}.${input.prompt === undefined ? "" : " Its first prompt was delivered."}`,
              }
            }).pipe(Effect.mapError(toolFailure("Unable to create session"))),
        })
        editor.add({
          name: "prompt",
          description:
            "Send a prompt to another top-level session. Only use this when the user explicitly asks you to message another session. Never use it for subagents, progress reports or replies: subagents report back through their final response, and follow-ups go through the subagent tool with the child's sessionID. Returns once the prompt is delivered, without waiting for a reply.",
          input: PromptInput,
          output: PromptOutput,
          options: { namespace: "opencode.session", codemode: true },
          execute: (input, context) =>
            Effect.gen(function* () {
              if (input.sessionID === context.sessionID)
                return yield* new ToolFailure({ message: "A session can't prompt itself." })
              const target = yield* sessions.get(input.sessionID)
              if (target.parentID !== undefined)
                return yield* new ToolFailure({
                  message: `Session ${target.id} is a subagent. Its parent sends it follow-ups with the subagent tool and the child's sessionID, and it reports back through its final response.`,
                })
              // A subagent's root is the session that started it, which gets its result as its final response.
              let id = (yield* sessions.get(context.sessionID)).parentID
              while (id) {
                if (id === target.id)
                  return yield* new ToolFailure({
                    message: `Session ${target.id} started this session. Put what you want to tell it in your final response, which it receives when you finish.`,
                  })
                id = (yield* sessions.get(id)).parentID
              }
              yield* authorizeDirectory(target.location.directory, context)
              const delivery = input.queue ? ("queue" as const) : ("steer" as const)
              const item = yield* sessions.prompt({
                sessionID: target.id,
                text: input.text,
                delivery,
                metadata: { [originKey]: { sessionID: context.sessionID } },
              })
              return {
                output: { sessionID: target.id, messageID: item.id, delivery },
                content: `Prompt delivered to session ${target.id}${input.queue ? ", queued behind its current work" : ""}.`,
              }
            }).pipe(Effect.mapError(toolFailure(`Unable to prompt session ${input.sessionID}`))),
        })
      })
      .pipe(Effect.orDie)
  }),
}
