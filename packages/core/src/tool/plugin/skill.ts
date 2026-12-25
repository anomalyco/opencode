export * as SkillTool from "./skill.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { ToolFailure } from "@opencode/ai/effect"
import { Effect, Schema } from "effect"
import { FSUtil } from "@opencode/util/fs-util"
import { Agent } from "../../agent.js"
import { Skill } from "../../skill.js"
import { Permission } from "../../permission.js"
import { SkillPlugin } from "../../plugin/skill.js"
import { SessionStore } from "../../session/store.js"

export const name = "skill"

export const Input = Schema.Struct({
  id: Skill.ID.annotate({ description: "The ID of an available skill or a skill explicitly referenced by the user" }),
})

export const Output = Schema.Struct({
  directory: Schema.String,
  content: Schema.String,
})
export const description = [
  "Load a specialized skill's instructions and resources into the current conversation when the task at hand matches its description.",
  "",
  "The skill ID must match an available skill or a skill explicitly referenced by the user.",
].join("\n")

export const toModelOutput = Skill.toModelOutput

const unableToLoad = (name: string, error?: unknown) =>
  new ToolFailure({ message: `Unable to load skill ${name}`, error })

export const Plugin = {
  id: "opencode.tool.skill",
  effect: Effect.fn("SkillTool.Plugin")(function* (ctx: Context) {
    const fs = yield* FSUtil.Service
    const skills = yield* Skill.Service
    const permission = yield* Permission.Service
    const agents = yield* Agent.Service
    const sessions = yield* SessionStore.Service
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
                const loaded = { ...skill, content: yield* skills.instructions(skill.id) }
                const virtualFiles = yield* skills.files(skill.id)
                const scoped = SkillPlugin.isOpencodeSkill(loaded)
                  ? yield* Effect.gen(function* () {
                      const session = yield* sessions.get(context.sessionID)
                      const agent = yield* agents.resolve(context.agent ?? session?.agent)
                      const policy = Permission.Policy.fromRules(
                        agent?.permissions ?? [{ action: "*", resource: "*", effect: "deny" }],
                        session?.permissions ?? [],
                      )
                      return SkillPlugin.forPolicy(loaded, virtualFiles, policy)
                    })
                  : { skill: loaded, files: virtualFiles }
                const { directory, output: content } = yield* Skill.prepare(fs, scoped.skill, scoped.files)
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
