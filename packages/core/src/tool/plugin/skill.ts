export * as SkillTool from "./skill.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import { Bus } from "../../bus.js"
import { Skill } from "../../skill.js"
import { Permission } from "../../permission.js"
import { SessionEvent } from "../../session/event.js"
import { optional } from "../../schema.js"

export const name = "skill"

export const Input = Schema.Struct({
  id: Skill.ID.annotate({ description: "The ID of an available skill or a skill explicitly referenced by the user" }),
  // WHY (K04): exclude/include record a session-local adherence control for later
  // compactions through this existing permission-checked entrance; load is the default.
  action: Schema.Literals(["load", "exclude", "include"]).pipe(optional),
})

export const Output = Schema.Struct({
  directory: Schema.String,
  content: Schema.String,
})
export const description = [
  "Load a specialized skill's instructions and resources into the current conversation when the task at hand matches its description.",
  "",
  "The skill ID must match an available skill or a skill explicitly referenced by the user.",
  "",
  "With action \"exclude\" or \"include\", record a session-local control so later compactions re-inject this skill or not; nothing is loaded.",
].join("\n")

export const toModelOutput = Skill.toModelOutput

const unableToLoad = (name: string, error?: unknown) =>
  new ToolFailure({ message: `Unable to load skill ${name}`, error })

export const Plugin = {
  id: "opencode.tool.skill",
  effect: Effect.fn("SkillTool.Plugin")(function* (ctx: Context) {
    const fs = yield* FSUtil.Service
    const bus = yield* Bus.Service
    const skills = yield* Skill.Service
    const permission = yield* Permission.Service
    yield* ctx.tool
      .transform((editor) =>
        editor.add({
          name,
          options: { codemode: false },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const skill = yield* skills
                .resolve(input.id)
                .pipe(Effect.mapError((error) => unableToLoad(input.id, error)))
              if (!skill) return yield* unableToLoad(input.id)
              return yield* Effect.gen(function* () {
                yield* permission.assert({
                  action: name,
                  ...(yield* skills.approval(skill.id)),
                  ...Permission.invocation(context),
                })
                // WHY (K04): only the active session (from the tool invocation) and a
                // resolved, known skill ID may write a control; it is durable synthetic
                // state, never model context and never a global config change.
                if (input.action === "exclude" || input.action === "include") {
                  yield* bus.publish(SessionEvent.Synthetic, {
                    sessionID: context.sessionID,
                    text: "",
                    metadata: { skillAdherence: { kind: input.action, skill: skill.id } },
                  })
                  const content =
                    input.action === "exclude"
                      ? `Skill ${skill.id} will not be re-injected after later compactions in this session.`
                      : `Skill ${skill.id} will be re-injected after later compactions in this session.`
                  return {
                    output: { directory: "", content },
                    content,
                    metadata: { name: skill.name, directory: "", action: input.action },
                  }
                }
                const { directory, output: content } = yield* Skill.prepare(
                  fs,
                  { ...skill, content: yield* skills.instructions(skill.id) },
                  yield* skills.files(skill.id),
                )
                return {
                  output: { directory, content },
                  content,
                  metadata: { name: skill.name, directory },
                }
              }).pipe(Effect.mapError((error) => unableToLoad(input.id, error)))
            }),
        }),
      )
      .pipe(Effect.orDie)
  }),
}
