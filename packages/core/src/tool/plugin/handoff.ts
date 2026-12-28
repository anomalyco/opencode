export * as HandoffTool from "./handoff.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { DateTime, Effect, Schema } from "effect"
import { Permission } from "../../permission.js"
import { SessionSide } from "../../session/side.js"
import { Session } from "../../session.js"

export const name = "handoff"

export const description = [
  "Pass a message from this /btw side thread to the main agent, which keeps working in the main session.",
  "Use it when the user wants the main agent to do something, such as changing files, or to know something, such as a decision.",
  "Write a short, self-contained message: the main agent hasn't seen this side thread. The user approves it before it is sent, and the main agent reads it once it finishes its current work.",
].join("\n")

export const Input = Schema.Struct({
  message: Schema.String.annotate({ description: "What the main agent should do or know" }),
})

export const Output = Schema.Struct({ sent: Schema.Boolean })

export const Plugin = {
  id: "opencode.tool.handoff",
  effect: Effect.fn("HandoffTool.Plugin")(function* (ctx: Context) {
    const permission = yield* Permission.Service
    const sessions = yield* Session.Service
    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: false, explicitPermission: true },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const thread = yield* sessions.get(context.sessionID)
              const main = yield* sessions.sideParent(context.sessionID)
              if (!main) return yield* new ToolFailure({ message: "handoff only works in a /btw side thread" })
              yield* permission.assert(
                {
                  action: name,
                  resources: ["*"],
                  metadata: { message: input.message, required: true },
                  ...Permission.invocation(context),
                },
                { explicit: true },
              )
              const started = DateTime.toEpochMillis(thread.time.created)
              // The thread's own questions, not the ones it copied from the main session.
              const questions = (yield* sessions.messages({
                sessionID: thread.id,
                type: "user",
                order: "asc",
              })).flatMap((message) =>
                message.type === "user" && DateTime.toEpochMillis(message.time.created) >= started
                  ? [message.text]
                  : [],
              )
              yield* sessions.synthetic({
                sessionID: main,
                text: SessionSide.handoffText({ message: input.message, questions }),
                description: SessionSide.handoffDescription(input.message),
                metadata: { source: "btw", sideID: thread.id },
                delivery: "queue",
              })
              return {
                output: { sent: true },
                content: "Sent to the main agent. It reads the message once it finishes its current work.",
              }
            }).pipe(
              Effect.mapError((error) =>
                error instanceof ToolFailure ? error : new ToolFailure({ message: "Could not hand off", error }),
              ),
            ),
        }),
      )
      .pipe(Effect.orDie)
  }),
}
