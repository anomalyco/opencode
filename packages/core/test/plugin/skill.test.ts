import { describe, expect } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { PermissionPolicy } from "@opencode/core/permission/policy"
import { Workspace } from "@opencode/core/workspace"
import { Document, Info } from "@opencode/schema/config"
import { Effect, Layer, Stream } from "effect"
import { SkillPlugin } from "@opencode/core/plugin/skill"
import { Skill } from "@opencode/core/skill"
import { Flag } from "@opencode/core/flag"
import { testEffect } from "../lib/effect"
import { host } from "./host"

const it = testEffect(AppNodeBuilder.build(Skill.node))
/** The tool and skill plugins read the environment to decide what only the server's host may offer. */
const localEnvironment = Layer.succeed(
  Environment.Service,
  Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true }),
)
const sandboxEnvironment = Layer.succeed(
  Environment.Service,
  Environment.workspace(Workspace.ID.make("wrk_skill"), Environment.makeMemoryDriver()),
)
const liveApi = Layer.succeed(CodeModeApi.Service, { fetch: () => Effect.succeed(new Response("ok")) })
const unavailableApi = Layer.succeed(CodeModeApi.Service, CodeModeApi.unavailable)
const disabledApi = Layer.succeed(CodeModeApi.Service, CodeModeApi.disabled)
const config = (plugins: Info["plugins"] = []) =>
  Layer.succeed(
    Config.Service,
    Config.Service.of({
      entries: () => Effect.succeed([new Document({ type: "document", info: new Info({ plugins }) })]),
      changes: () => Stream.never,
    }),
  )

describe("SkillPlugin.Plugin", () => {
  it.effect("registers built-in skills", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* SkillPlugin.Plugin.effect(
        host({
          app: { name: "test", version: "1.2.3", channel: "beta" },
          skill: {
            list: () => Effect.die("unused skill.list"),
            transform: skill.transform,
            reload: skill.reload,
          },
        }),
      ).pipe(
        Effect.provide(config()),
        Effect.provide(Flag.testLayer()),
        Effect.provide(localEnvironment),
        Effect.provide(unavailableApi),
      )
      const skills = yield* skill.list()
      const report = skills.find((item) => item.id === "report")

      expect(skills).toContainEqual(
        expect.objectContaining({
          id: "opencode",
          name: "OpenCode",
          path: "skill://opencode/SKILL.md",
          description: expect.stringContaining("any question about OpenCode itself"),
        }),
      )
      expect(skills).toContainEqual(
        expect.objectContaining({
          id: "report",
          name: "Report",
          path: "skill://report/SKILL.md",
          description: expect.stringContaining("opencode issue"),
        }),
      )
      expect(report?.content).toContain("- opencode version: 1.2.3")
      expect(report?.content).toContain("- install/channel: beta")
    }),
  )

  it.effect("reports canonical configured plugin sources with existing labels and ordering", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* SkillPlugin.Plugin.effect(
        host({
          skill: {
            list: () => Effect.die("unused skill.list"),
            transform: skill.transform,
            reload: skill.reload,
          },
        }),
      )
      const report = (yield* skill.list()).find((item) => item.id === "report")
      expect(report?.content).toContain("- Active plugins: -disabled, local.ts, package-plugin, package-plugin")
    }).pipe(
      Effect.provide(
        config(["package-plugin", "-disabled", "local.ts", { package: "package-plugin", options: { enabled: true } }]),
      ),
      Effect.provide(Flag.testLayer()),
      Effect.provide(localEnvironment),
      Effect.provide(unavailableApi),
    ),
  )

  it.effect("leaves opencode:// fetch out of the opencode skill in a confined workspace environment", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      yield* SkillPlugin.Plugin.effect(
        host({
          skill: { list: () => Effect.die("unused skill.list"), transform: skill.transform, reload: skill.reload },
        }),
      ).pipe(
        Effect.provide(config()),
        Effect.provide(Flag.testLayer([], { app: { channel: "local" } })),
        Effect.provide(sandboxEnvironment),
        Effect.provide(liveApi),
      )
      const opencode = (yield* skill.list()).find((item) => item.id === "opencode")
      expect(opencode?.content).toBe(SkillPlugin.OpencodeContent)
      expect(opencode?.content).not.toContain("opencode://")
      expect(yield* skill.files(Skill.ID.make("opencode"))).toEqual([])
    }),
  )

  it.effect("leaves opencode:// fetch out of the opencode skill when CodeModeApi is unavailable or disabled", () =>
    Effect.gen(function* () {
      const skill = yield* Skill.Service
      for (const apiLayer of [unavailableApi, disabledApi]) {
        yield* SkillPlugin.Plugin.effect(
          host({
            skill: { list: () => Effect.die("unused skill.list"), transform: skill.transform, reload: skill.reload },
          }),
        ).pipe(
          Effect.provide(config()),
          Effect.provide(Flag.testLayer([], { app: { channel: "local" } })),
          Effect.provide(localEnvironment),
          Effect.provide(apiLayer),
        )
        const opencode = (yield* skill.list()).find((item) => item.id === "opencode")
        expect(opencode?.content).toBe(SkillPlugin.OpencodeContent)
        expect(opencode?.content).not.toContain("opencode://")
        expect(yield* skill.files(Skill.ID.make("opencode"))).toEqual([])
      }
    }),
  )

  it.effect(
    "advertises opencode:// fetch when available and strips it when policy denies opencode_api or execute",
    () =>
      Effect.gen(function* () {
        const skill = yield* Skill.Service
        yield* SkillPlugin.Plugin.effect(
          host({
            skill: { list: () => Effect.die("unused skill.list"), transform: skill.transform, reload: skill.reload },
          }),
        ).pipe(
          Effect.provide(config()),
          Effect.provide(Flag.testLayer([], { app: { channel: "local" } })),
          Effect.provide(localEnvironment),
          Effect.provide(liveApi),
        )
        const opencode = (yield* skill.list()).find((item) => item.id === "opencode")!
        const files = yield* skill.files(opencode.id)
        expect(opencode.content).toContain("opencode://")
        expect(files).toContain(Skill.parseFilePath("api.md")!)

        const shellDenied = SkillPlugin.forPolicy(
          opencode,
          files,
          PermissionPolicy.fromRules([
            { action: "*", resource: "*", effect: "allow" },
            { action: "shell", resource: "*", effect: "deny" },
            { action: "webfetch", resource: "*", effect: "deny" },
          ]),
        )
        expect(shellDenied.skill.content).toContain("opencode://")
        expect(shellDenied.files).toEqual(files)

        for (const action of ["opencode_api", "execute"] as const) {
          const stripped = SkillPlugin.forPolicy(
            opencode,
            files,
            PermissionPolicy.fromRules([
              { action: "*", resource: "*", effect: "allow" },
              { action, resource: "*", effect: "deny" },
            ]),
          )
          expect(stripped.skill.content).toBe(SkillPlugin.OpencodeContent)
          expect(stripped.skill.content).not.toContain("opencode://")
          expect(stripped.files).toEqual([])
        }
      }),
  )
})
