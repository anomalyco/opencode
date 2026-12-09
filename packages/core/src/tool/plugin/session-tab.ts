export * as SessionTabTools from "./session-tab.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Model } from "@opencode/schema/model"
import { AbsolutePath } from "@opencode/schema/schema"
import { SessionTab } from "@opencode/schema/session-tab"
import { FSUtil } from "@opencode/util/fs-util"
import { Deferred, Duration, Effect, Schema } from "effect"
import { Environment } from "../../environment/index.js"
import { FileAccess } from "../../file-access.js"
import { Session } from "../../session.js"
import { toolFailure } from "../runtime.js"

/** How long a tab request waits for a desktop window or TUI to confirm it. */
export const ACK_TIMEOUT = Duration.seconds(5)

const TabMode = Schema.Literals(["background", "focus", "none"])

export const OpenInput = Schema.Struct({
  sessionID: Session.ID.annotate({ description: "The session to open as a tab." }),
  focus: Schema.optionalKey(Schema.Boolean).annotate({
    description: "Also switch to the tab. Defaults to false: the tab opens in the background.",
  }),
})

const OpenOutput = Schema.Struct({ sessionID: Session.ID, opened: Schema.Boolean, focused: Schema.Boolean })

export const CloseInput = Schema.Struct({
  sessionID: Schema.optionalKey(Session.ID).annotate({ description: "Omit to close the current session's tab." }),
})

const CloseOutput = Schema.Struct({ sessionID: Session.ID, closed: Schema.Boolean })

export const CreateInput = Schema.Struct({
  title: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))).annotate({
    description: "Omit to let OpenCode title the session from its first prompt.",
  }),
  directory: Schema.optionalKey(AbsolutePath.check(Schema.isMinLength(1))).annotate({
    description:
      "An existing directory for the new session, relative to the current session's directory or absolute. Supports ~. Omit to use the current session's directory.",
  }),
  model: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))).annotate({
    description: 'Model reference: "provider/model-id" or "provider/model-id#variant". Omit to use the current model.',
  }),
  prompt: Schema.optionalKey(Schema.String.check(Schema.isMinLength(1))).annotate({
    description: "A first message to send the new session.",
  }),
  tab: Schema.optionalKey(TabMode).annotate({
    description:
      'Open the new session as a tab in connected desktop windows and TUIs: "background" (default), "focus" to switch to it, or "none".',
  }),
})

const CreateOutput = Schema.Struct({ sessionID: Session.ID, directory: AbsolutePath })

export const Plugin = {
  id: SessionTab.Definition.id,
  effect: Effect.fn("SessionTabTools.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const access = yield* FileAccess.Service
    const environment = yield* Environment.Service
    const fs = yield* FSUtil.Service
    // Requests waiting for a client's answer. Clients answer in the Location the event came from, so this instance.
    const waiting = new Map<string, { error?: string; done: Deferred.Deferred<void> }>()

    const rpc = yield* ctx.rpc
      .register(SessionTab.Definition, {
        opened: (input) =>
          Effect.gen(function* () {
            const request = waiting.get(input.requestID)
            // A client that could not open the tab says why; another client may still succeed.
            if (request && input.error) request.error = input.error
            else if (request) yield* Deferred.succeed(request.done, undefined)
            return null
          }),
        closed: (input) =>
          Effect.gen(function* () {
            const request = waiting.get(input.requestID)
            if (request) yield* Deferred.succeed(request.done, undefined)
            return null
          }),
      })
      .pipe(Effect.orDie)

    const request = Effect.fn("SessionTabTools.request")(function* (
      emit: (requestID: string) => Effect.Effect<void, unknown>,
      unconfirmed: string,
    ) {
      const requestID = crypto.randomUUID()
      const done = yield* Deferred.make<void>()
      const entry: { error?: string; done: typeof done } = { done }
      waiting.set(requestID, entry)
      return yield* Effect.gen(function* () {
        yield* emit(requestID)
        yield* Deferred.await(done).pipe(
          Effect.timeoutOrElse({
            duration: ACK_TIMEOUT,
            orElse: () => Effect.fail(new ToolFailure({ message: entry.error ?? unconfirmed })),
          }),
        )
      }).pipe(Effect.ensuring(Effect.sync(() => waiting.delete(requestID))))
    })

    const open = (sessionID: Session.ID, focus: boolean) =>
      request(
        (requestID) => rpc.events.emit("open", { requestID, sessionID, focus }),
        "No desktop window or TUI confirmed the tab. An answer may have been lost; check the tabs before retrying.",
      )

    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name: "open",
          description:
            "Open an existing session as a tab in every connected OpenCode desktop window and TUI that shows tabs, only when the user asks. It leaves focus alone unless focus is true, and does not prompt or interrupt the session. Succeeds once one of them confirms.",
          input: OpenInput,
          output: OpenOutput,
          options: { namespace: "opencode.tab", codemode: true },
          execute: (input) =>
            Effect.gen(function* () {
              yield* sessions.get(input.sessionID)
              const focus = input.focus ?? false
              yield* open(input.sessionID, focus)
              return {
                output: { sessionID: input.sessionID, opened: true, focused: focus },
                content: `Opened the tab for ${input.sessionID}${focus ? " and focused it" : " in the background"}.`,
              }
            }).pipe(Effect.mapError(toolFailure(`Unable to open a tab for ${input.sessionID}`))),
        })
        editor.add({
          name: "close",
          description:
            "Close a session's tab in every connected OpenCode desktop window and TUI, or omit sessionID for the current session's tab, only when the user asks. The conversation and any running agent stay.",
          input: CloseInput,
          output: CloseOutput,
          options: { namespace: "opencode.tab", codemode: true },
          execute: (input, context) => {
            const sessionID = input.sessionID ?? context.sessionID
            return request(
              (requestID) => rpc.events.emit("close", { requestID, sessionID }),
              "No desktop window or TUI confirmed closing the tab. It may already be closed.",
            ).pipe(
              Effect.as({ output: { sessionID, closed: true }, content: `Closed the tab for ${sessionID}.` }),
              Effect.mapError(toolFailure(`Unable to close the tab for ${sessionID}`)),
            )
          },
        })
        editor.add({
          name: "create",
          description:
            "Create an independent session, only when the user asks for one. It runs the current agent with the current session's permissions, and opens as a background tab unless tab says otherwise. For ordinary delegation use the subagent tool instead: subagents report back, independent sessions don't.",
          input: CreateInput,
          output: CreateOutput,
          options: { namespace: "opencode.session", codemode: { pinned: true } },
          execute: (input, context) =>
            Effect.gen(function* () {
              const caller = yield* sessions.get(context.sessionID)
              const location = yield* Effect.gen(function* () {
                if (input.directory === undefined) return caller.location
                // A workspace session's `workspaceID` confines its paths, and only the local host has other directories.
                if (!environment.local || caller.location.workspaceID !== undefined)
                  return yield* new ToolFailure({
                    message: "A session in a workspace environment can only create sessions in its own directory.",
                  })
                const directory = AbsolutePath.make(
                  FileAccess.resolvePath(caller.location.directory, input.directory.trim()),
                )
                // A directory outside the project needs the same approval as reaching outside it; its worktrees don't.
                if (!(yield* fs.isDir(directory)))
                  return yield* new ToolFailure({ message: `Directory does not exist: ${directory}` })
                const target = yield* access.resolve({ path: directory, kind: "directory" })
                const worktrees = target.externalDirectory
                  ? yield* ctx.worktree.list({ projectID: ctx.location.project.id })
                  : []
                if (!worktrees.some((worktree) => FSUtil.contains(worktree.directory, directory)))
                  yield* access.authorizeExternal([target], context)
                return { directory }
              })
              const model = yield* Effect.try({
                try: () => (input.model === undefined ? caller.model : Model.Ref.parse(input.model)),
                catch: (error) => new ToolFailure({ message: `Invalid model reference: ${input.model}`, error }),
              })
              // The caller's agent and rules, so a new session can't do what its creator may not.
              const session = yield* sessions.create({
                location,
                ...(input.title !== undefined ? { title: input.title } : {}),
                ...(caller.agent !== undefined ? { agent: caller.agent } : {}),
                ...(model !== undefined ? { model } : {}),
                ...(caller.permissions !== undefined ? { permissions: caller.permissions } : {}),
              })
              const mode = input.tab ?? "background"
              // Unconfirmed and best effort: the session exists either way, and a server with no client attached
              // would only wait out the timeout. A late answer finds no waiting request and is dropped.
              const requested =
                mode !== "none" &&
                (yield* rpc.events
                  .emit("open", { requestID: crypto.randomUUID(), sessionID: session.id, focus: mode === "focus" })
                  .pipe(
                    Effect.as(true),
                    Effect.catchCause((cause) =>
                      Effect.logWarning("failed to request a tab", { sessionID: session.id, cause }).pipe(
                        Effect.as(false),
                      ),
                    ),
                  ))
              if (input.prompt !== undefined) yield* ctx.session.prompt({ sessionID: session.id, text: input.prompt })
              const tabNote = requested
                ? ` Asked connected desktop windows and TUIs to open its tab${mode === "focus" ? " and focus it" : " in the background"}.`
                : ""
              return {
                output: { sessionID: session.id, directory: session.location.directory },
                content: `Created session ${session.id} in ${session.location.directory}.${tabNote}${
                  input.prompt !== undefined ? " Sent its first prompt." : ""
                }`,
              }
            }).pipe(Effect.mapError(toolFailure("Unable to create a session"))),
        })
      })
      .pipe(Effect.orDie)
  }),
}
