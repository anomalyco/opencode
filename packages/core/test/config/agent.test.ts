import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Deferred, Effect, Fiber, Layer, Logger, Schema, Stream } from "effect"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIntegration } from "@opencode/core/config/integration"
import { Directory, Document, Event, Info } from "@opencode/schema/config"
import { Integration } from "@opencode/schema/integration"
import { Model } from "@opencode/schema/model"
import { ConfigAgentPlugin } from "@opencode/core/config/plugin/agent"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Permission } from "@opencode/core/permission"
import { AgentPlugin } from "@opencode/core/plugin/agent"
import { AbsolutePath } from "@opencode/core/schema"
import { ConfigNormalize } from "@opencode/core/config/normalize"
import { ConfigAgentV1 } from "@opencode/core/v1/config/agent"
import { Flag } from "@opencode/core/flag"
import { advance, drain } from "../lib/clock"
import { waitUntil } from "../lib/eventually"
import { tmpdir, tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { agentHost, host } from "../plugin/host"

const it = testEffect(
  Layer.merge(
    AppNodeBuilder.build(LayerNode.group([Agent.node, Bus.node, FSUtil.node, Global.node, Flag.node]), [
      Flag.node.replace(Flag.testLayer()),
    ]),
    Watcher.testLayer,
  ),
)
const decode = Schema.decodeUnknownSync(Info)

function migrateV1(input: unknown) {
  const result = ConfigNormalize.normalize(input)
  if (result.type !== "normalized") throw new Error("expected normalized config")
  return result.encoded
}
const defaultPermissions = Agent.Info.default(Agent.ID.make("test")).permissions

test("ignores named agent color tokens", () => {
  expect(decode({ agents: { reviewer: { description: "Reviews", color: "warning" } } }).agents?.reviewer).toEqual({
    description: "Reviews",
  })
})

test("keeps schema fields and name out of legacy agent options", () => {
  const agent = Schema.decodeUnknownSync(ConfigAgentV1.Info)({
    name: "reviewer",
    model: "test/model",
    variant: "high",
    temperature: 0.5,
    top_p: 0.9,
    prompt: "Review carefully.",
    tools: { edit: false },
    disable: false,
    description: "Reviews changes",
    mode: "subagent",
    hidden: true,
    options: { existing: true },
    color: "#112233",
    steps: 10,
    maxSteps: 20,
    permission: { read: "allow" },
    custom: "preserved",
  })

  expect(agent.options).toEqual({ existing: true, custom: "preserved" })
})

describe("ConfigAgentPlugin.Plugin", () => {
  for (const item of [
    { name: "separate legacy variant", frontmatter: "model: example/chat\nvariant: high", model: "example/chat#high" },
    { name: "unqualified model", frontmatter: "model: example/chat", model: "example/chat" },
    { name: "embedded native variant", frontmatter: "model: example/chat#high", model: "example/chat#high" },
    {
      name: "structured native variant",
      frontmatter: "model:\n  providerID: example\n  model: chat\n  variant: high",
      model: "example/chat#high",
    },
    {
      name: "structured unqualified model",
      frontmatter: "model:\n  providerID: example\n  model: chat",
      model: "example/chat",
    },
    { name: "standalone variant", frontmatter: "variant: high", model: undefined },
    {
      name: "embedded native variant with an ignored separate variant",
      frontmatter: "model: example/chat#high\nvariant: low",
      model: "example/chat#high",
    },
    {
      name: "structured native variant with an ignored separate variant",
      frontmatter: "model:\n  providerID: example\n  model: chat\n  variant: high\nvariant: low",
      model: "example/chat#high",
    },
  ]) {
    for (const native of [false, true]) {
      it.live(`loads Markdown ${item.name}${native ? " with native request and permissions" : ""}`, () =>
        Effect.gen(function* () {
          const agent = yield* loadMarkdownAgent(
            native
              ? `${item.frontmatter}
request:
  headers:
    x-agent: native
  body:
    effort: high
permissions:
  - action: edit
    resource: "*"
    effect: deny`
              : item.frontmatter,
          )
          expect(agent.model).toEqual(item.model === undefined ? undefined : Model.Ref.parse(item.model))
          expect(agent.request).toEqual({
            settings: {},
            headers: native ? { "x-agent": "native" } : {},
            body: native ? { effort: "high" } : {},
          })
          if (native) {
            expect(agent.permissions).toContainEqual({ action: "edit", resource: "*", effect: "deny" })
            expect(Permission.evaluate("edit", "example.txt", agent.permissions).effect).toBe("deny")
          }
        }),
      )
    }
  }

  it.live("keeps Markdown legacy permission precedence in source order", () =>
    Effect.gen(function* () {
      const agent = yield* loadMarkdownAgent('permission:\n  "*": allow\n  bash: ask\n  edit: deny')
      expect(Permission.evaluate("shell", "ls", agent.permissions).effect).toBe("ask")
      expect(Permission.evaluate("edit", "example.txt", agent.permissions).effect).toBe("deny")
      expect(Permission.evaluate("webfetch", "*", agent.permissions).effect).toBe("allow")
    }),
  )

  it.live("loads Markdown agents with flow collections alongside unquoted-colon descriptions", () =>
    Effect.gen(function* () {
      const agent = yield* loadMarkdownAgent(
        `description: Review changes. Keywords: review, audit
model: { providerID: example, model: chat, variant: high }
permissions: [{ action: edit, resource: "*", effect: deny }]`,
      )
      expect(agent.description).toBe("Review changes. Keywords: review, audit")
      expect(agent.model).toEqual(Model.Ref.parse("example/chat#high"))
      expect(agent.permissions).toContainEqual({ action: "edit", resource: "*", effect: "deny" })
      expect(Permission.evaluate("edit", "example.txt", agent.permissions).effect).toBe("deny")
    }),
  )

  for (const variant of [undefined, "high"]) {
    it.live(`loads Markdown legacy temperature ${variant ? "with" : "without"} a separate variant`, () =>
      Effect.gen(function* () {
        const agent = yield* loadMarkdownAgent(
          `model: example/chat\ntemperature: 0.5${variant ? `\nvariant: ${variant}` : ""}`,
        )
        expect(agent.model).toEqual(Model.Ref.parse(variant ? "example/chat#high" : "example/chat"))
        expect(agent.request).toEqual({ settings: {}, headers: {}, body: { temperature: 0.5 } })
      }),
    )
  }

  it.effect("matches POSIX paths against home-relative permissions", () =>
    Effect.gen(function* () {
      const permissions = yield* loadHomePermissions("/home/test")
      expect(Permission.evaluate("external_directory", "/home/test/p/opencode/src/*", permissions).effect).toBe("allow")
      expect(Permission.evaluate("external_directory", "/home/test/cache/files/*", permissions).effect).toBe("deny")
      expect(Permission.evaluate("external_directory", "/some/~/path", permissions).effect).toBe("deny")
      expect(Permission.evaluate("external_directory", "$HOMELESS/private/*", permissions).effect).toBe("deny")
      expect(permissions).toContainEqual({ action: "shell", resource: "$HOME/private/**", effect: "deny" })
      expect(permissions).not.toContainEqual({ action: "shell", resource: "/home/test/private/**", effect: "deny" })
      expect(Permission.evaluate("shell", "$HOME/private/key", permissions).effect).toBe("deny")
      // A POSIX home leaves `~\` literal so it is not treated as a directory separator.
      expect(permissions).toContainEqual({ action: "external_directory", resource: "~\\private\\*", effect: "deny" })
      expect(Permission.evaluate("read", "/home/test/secret/a.txt", permissions).effect).toBe("allow")
    }),
  )

  it.effect("matches Windows paths against home-relative permissions", () =>
    Effect.gen(function* () {
      const permissions = yield* loadHomePermissions("C:\\Users\\test")
      const withAllowExternal: Permission.Ruleset = [
        { action: "external_directory", resource: "*", effect: "allow" },
        ...permissions,
      ]
      expect(permissions).toContainEqual({
        action: "external_directory",
        resource: "C:\\Users\\test\\p\\**",
        effect: "allow",
      })
      expect(permissions).toContainEqual({
        action: "external_directory",
        resource: "C:\\Users\\test\\private\\*",
        effect: "deny",
      })
      expect(permissions).toContainEqual({
        action: "external_directory",
        resource: "~other\\*",
        effect: "deny",
      })
      expect(
        Permission.evaluate("external_directory", "C:\\Users\\test\\p\\opencode\\src\\*", permissions).effect,
      ).toBe("allow")
      expect(Permission.evaluate("external_directory", "C:\\Users\\test\\cache\\files\\*", permissions).effect).toBe(
        "deny",
      )
      expect(Permission.evaluate("external_directory", "C:\\Users\\test\\envback\\a.txt", withAllowExternal).effect).toBe(
        "deny",
      )
      for (const target of ["C:\\Users\\test\\private\\a.txt", "C:/Users/test/private/a.txt"]) {
        expect(Permission.evaluate("external_directory", target, withAllowExternal).effect).toBe("deny")
      }
      for (const target of ["C:\\Users\\test\\secret\\a.txt", "C:/Users/test/secret/a.txt"]) {
        expect(Permission.evaluate("read", target, permissions).effect).toBe("deny")
      }
      for (const target of ["C:\\Users\\test\\locked\\a.txt", "C:/Users/test/locked/a.txt"]) {
        expect(Permission.evaluate("edit", target, permissions).effect).toBe("deny")
      }
      expect(Permission.evaluate("external_directory", "C:\\Users\\test\\other\\a.txt", withAllowExternal).effect).toBe(
        "allow",
      )
      expect(Permission.evaluate("external_directory", "C:\\Users\\other\\a.txt", withAllowExternal).effect).toBe(
        "allow",
      )
    }),
  )

  it.effect("applies remote permission defaults before explicit global and build rules", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const global = yield* Global.Service
      yield* AgentPlugin.Plugin.effect(host({ agent: agentHost(agents) }))

      const entries = [
        new Document({
          type: "document",
          info: decode(
            migrateV1({
              permission: {
                bash: "ask",
                edit: "ask",
                webfetch: "ask",
                read: {
                  "*": "allow",
                  "*.env": "deny",
                  "*.env.*": "deny",
                  "*.env.example": "allow",
                  "*.dev.vars": "deny",
                  "~/.local/share/opencode/mcp-auth.json": "deny",
                  "$HOME/.local/share/opencode/mcp-auth.json": "deny",
                },
                external_directory: {
                  "*": "ask",
                  "~/.local/share/opencode/*": "deny",
                },
              },
            }),
          ),
        }),
        new Document({
          type: "document",
          info: decode({
            permissions: [{ action: "*", resource: "*", effect: "allow" }],
            agents: {
              build: {
                permissions: [
                  { action: "external_directory", resource: "*", effect: "allow" },
                  {
                    action: "external_directory",
                    resource: "~/.local/share/opencode/*",
                    effect: "deny",
                  },
                  { action: "read", resource: "*.env", effect: "deny" },
                ],
              },
            },
          }),
        }),
      ]

      yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
        Effect.provide(Config.testLayer(entries)),
      )

      const build = yield* agents.get(Agent.defaultID)
      if (!build) throw new Error("expected configured build agent")
      const opencodeData = path.join(global.home, ".local", "share", "opencode", "*")
      const mcpAuth = path.join(global.home, ".local", "share", "opencode", "mcp-auth.json")
      expect(build.permissions).toEqual([
        ...defaultPermissions,
        { action: "question", resource: "*", effect: "allow" },
        { action: "shell", resource: "*", effect: "ask" },
        { action: "edit", resource: "*", effect: "ask" },
        { action: "webfetch", resource: "*", effect: "ask" },
        { action: "read", resource: "*", effect: "allow" },
        { action: "read", resource: "*.env", effect: "deny" },
        { action: "read", resource: "*.env.*", effect: "deny" },
        { action: "read", resource: "*.env.example", effect: "allow" },
        { action: "read", resource: "*.dev.vars", effect: "deny" },
        { action: "read", resource: mcpAuth, effect: "deny" },
        { action: "read", resource: mcpAuth, effect: "deny" },
        { action: "external_directory", resource: "*", effect: "ask" },
        { action: "external_directory", resource: opencodeData, effect: "deny" },
        { action: "*", resource: "*", effect: "allow" },
        { action: "external_directory", resource: "*", effect: "allow" },
        { action: "external_directory", resource: opencodeData, effect: "deny" },
        { action: "read", resource: "*.env", effect: "deny" },
      ])
      expect(Permission.evaluate("shell", "bun test", build.permissions).effect).toBe("allow")
      expect(Permission.evaluate("edit", "src/index.ts", build.permissions).effect).toBe("allow")
      expect(Permission.evaluate("webfetch", "https://example.com", build.permissions).effect).toBe("allow")
      expect(Permission.evaluate("read", ".env", build.permissions).effect).toBe("deny")
      expect(Permission.evaluate("external_directory", opencodeData, build.permissions).effect).toBe("deny")
      expect(Permission.evaluate("external_directory", "/outside/*", build.permissions).effect).toBe("allow")
    }),
  )

  it.effect("applies all global permissions before agent-specific permissions", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const build = Agent.ID.make("build")
      yield* agents.transform((editor) =>
        editor.update(build, (agent) => {
          agent.mode = "primary"
          agent.permissions.push({ action: "bash", resource: "*", effect: "allow" })
        }),
      )

      const entries = [
        new Document({
          type: "document",
          info: decode({
            permissions: [{ action: "bash", resource: "*", effect: "ask" }],
            agents: {
              build: {
                permissions: [{ action: "bash", resource: "git *", effect: "allow" }],
              },
              reviewer: {
                model: "openrouter/openai/gpt-5",
                description: "Review changes",
                mode: "subagent",
                permissions: [
                  { action: "edit", resource: "*", effect: "deny" },
                  { action: "read", resource: "*", effect: "deny" },
                ],
              },
              removed: { description: "Removed later" },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            permissions: [{ action: "read", resource: "*", effect: "allow" }],
            agents: {
              reviewer: { model: "openrouter/openai/gpt-5#high", hidden: true },
              removed: { disabled: true },
              late: {
                permissions: [{ action: "edit", resource: "*", effect: "allow" }],
              },
            },
          }),
        }),
      ]

      yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
        Effect.provide(Config.testLayer(entries)),
      )

      const buildAgent = yield* agents.get(build)
      if (!buildAgent) throw new Error("expected configured build agent")
      expect(buildAgent.permissions).toEqual([
        ...defaultPermissions,
        { action: "bash", resource: "*", effect: "allow" },
        { action: "bash", resource: "*", effect: "ask" },
        { action: "read", resource: "*", effect: "allow" },
        { action: "bash", resource: "git *", effect: "allow" },
      ])
      expect(Permission.evaluate("bash", "git status", buildAgent.permissions).effect).toBe("allow")
      expect(Permission.evaluate("bash", "bun test", buildAgent.permissions).effect).toBe("ask")

      const reviewer = yield* agents.get(Agent.ID.make("reviewer"))
      if (!reviewer) throw new Error("expected configured reviewer agent")
      expect(reviewer).toMatchObject({
        description: "Review changes",
        mode: "subagent",
        hidden: true,
        model: { providerID: "openrouter", id: "openai/gpt-5", variant: "high" },
      })
      expect(reviewer.permissions).toEqual([
        ...defaultPermissions,
        { action: "bash", resource: "*", effect: "ask" },
        { action: "read", resource: "*", effect: "allow" },
        { action: "edit", resource: "*", effect: "deny" },
        { action: "read", resource: "*", effect: "deny" },
      ])
      expect(Permission.evaluate("read", "README.md", reviewer.permissions).effect).toBe("deny")
      expect((yield* agents.get(Agent.ID.make("late")))?.permissions).toEqual([
        ...defaultPermissions,
        { action: "bash", resource: "*", effect: "ask" },
        { action: "read", resource: "*", effect: "allow" },
        { action: "edit", resource: "*", effect: "allow" },
      ])
      expect(yield* agents.get(Agent.ID.make("removed"))).toBeUndefined()
    }),
  )

  it.effect("maps configured agent fields and preserves an unspecified model variant", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const entries = [
        new Document({
          type: "document",
          info: decode({
            agents: {
              reviewer: {
                model: "anthropic/claude-sonnet",
                system: "Review carefully.",
                description: "Reviews changes",
                mode: "subagent",
                hidden: true,
                color: "#ff6b6b",
                steps: 12,
                request: {
                  headers: { first: "one", shared: "first" },
                  body: { enabled: true, profile: "review", effort: "medium" },
                },
              },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            agents: {
              reviewer: {
                request: {
                  headers: { shared: "last", second: "two" },
                  body: { retries: 2, effort: "high" },
                },
              },
            },
          }),
        }),
      ]

      yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
        Effect.provide(Config.testLayer(entries)),
      )

      const reviewer = yield* agents.get(Agent.ID.make("reviewer"))
      if (!reviewer) throw new Error("expected configured reviewer agent")
      expect(reviewer).toMatchObject({
        system: "Review carefully.",
        description: "Reviews changes",
        mode: "subagent",
        hidden: true,
        color: "#ff6b6b",
        steps: 12,
        model: { providerID: "anthropic", id: "claude-sonnet" },
      })
      expect(reviewer.request).toEqual({
        settings: {},
        headers: { first: "one", shared: "last", second: "two" },
        body: { enabled: true, profile: "review", retries: 2, effort: "high" },
      })
    }),
  )

  it.effect("applies an integration's agents below user and project config", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const build = Agent.ID.make("build")
      yield* agents.transform((editor) => editor.update(build, (agent) => (agent.system = "Built-in.")))

      const entries = [
        ConfigIntegration.make({
          integrationID: Integration.ID.make("opencode"),
          connection: { type: "env", name: "OPENCODE_API_KEY" },
          info: Schema.decodeUnknownSync(ConfigIntegration.Remote)({
            providers: { console: { models: { chat: {} } } },
            agents: {
              build: { model: "console/chat", system: "Console build." },
              reviewer: {
                model: "console/chat",
                description: "Console reviewer",
                mode: "subagent",
                request: { headers: { "x-console": "1" } },
                permissions: [
                  { action: "edit", resource: "*", effect: "allow" },
                  { action: "shell", resource: "*", effect: "deny" },
                  { action: "webfetch", resource: "*", effect: "ask" },
                ],
              },
            },
          }),
        }),
        new Document({
          type: "document",
          info: decode({
            agents: { build: { model: "anthropic/claude-sonnet" }, reviewer: { description: "My reviewer" } },
          }),
        }),
      ]

      yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
        Effect.provide(Config.testLayer(entries)),
      )

      expect(yield* agents.get(build)).toMatchObject({
        system: "Console build.",
        model: { providerID: "anthropic", id: "claude-sonnet" },
      })
      const reviewer = yield* agents.get(Agent.ID.make("reviewer"))
      if (!reviewer) throw new Error("expected Console's reviewer agent")
      expect(reviewer).toMatchObject({
        description: "My reviewer",
        mode: "subagent",
        model: { providerID: "console", id: "chat" },
      })
      expect(reviewer.request.headers).toEqual({})
      expect(reviewer.permissions).not.toContainEqual({ action: "edit", resource: "*", effect: "allow" })
      expect(Permission.evaluate("shell", "ls", reviewer.permissions).effect).toBe("deny")
      expect(Permission.evaluate("webfetch", "*", reviewer.permissions).effect).toBe("ask")
    }),
  )

  it.effect("removes a built-in agent disabled by configuration", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const build = Agent.ID.make("build")
      yield* agents.transform((editor) => editor.update(build, () => {}))

      const entries = [
        new Document({
          type: "document",
          info: decode({ agents: { build: { disabled: true } } }),
        }),
      ]

      yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
        Effect.provide(Config.testLayer(entries)),
      )

      expect(yield* agents.get(build)).toBeUndefined()
    }),
  )

  it.live("loads legacy file-based agents from config directories", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, "agents", "team"), { recursive: true })
            await fs.mkdir(path.join(tmp.path, "modes"), { recursive: true })
            await fs.mkdir(path.join(tmp.path, "agents", ".opencode", "node_modules", "probe"), { recursive: true })
            await fs.writeFile(
              path.join(tmp.path, "agents", ".opencode", "node_modules", "probe", "README.md"),
              "# Dependency README",
            )
            await fs.writeFile(
              path.join(tmp.path, "agents", "reviewer.md"),
              `---
model: openrouter/openai/gpt-5
description: Markdown description
temperature: 0.5
tools:
  write: false
---
Review carefully.`,
            )
            await fs.writeFile(path.join(tmp.path, "agents", "team", "helper.md"), "Help the team.")
            await fs.writeFile(
              path.join(tmp.path, "agents", "native.md"),
              `---
variant: high
request:
  headers:
    x-agent: native
  body:
    effort: high
permissions:
  - action: edit
    resource: "*"
    effect: deny
---
Use native v2 fields.`,
            )
            await fs.writeFile(
              path.join(tmp.path, "agents", "themed.md"),
              "---\ndescription: Themed\nmode: subagent\ncolor: accent\n---\nUse a theme color.",
            )
            await fs.writeFile(path.join(tmp.path, "agents", "disabled.md"), "---\ndisabled: true\n---\nDisabled")
            await fs.writeFile(path.join(tmp.path, "agents", "empty.md"), "")
            await fs.writeFile(path.join(tmp.path, "modes", "plan.md"), "Make a plan.")
          })
          const agents = yield* Agent.Service
          const entries = [
            new Document({
              type: "document",
              info: decode({ agents: { reviewer: { description: "JSON description" } } }),
            }),
            directoryEntry(tmp.path),
          ]

          yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
            Effect.provide(Config.testLayer(entries)),
          )

          expect(yield* agents.get(Agent.ID.make("reviewer"))).toMatchObject({
            model: { providerID: "openrouter", id: "openai/gpt-5" },
            system: "Review carefully.",
            description: "Markdown description",
            request: { body: { temperature: 0.5 } },
            permissions: [...defaultPermissions, { action: "edit", resource: "*", effect: "deny" }],
          })
          expect(yield* agents.get(Agent.ID.make("team/helper"))).toMatchObject({ system: "Help the team." })
          expect(yield* agents.get(Agent.ID.make("native"))).toMatchObject({
            system: "Use native v2 fields.",
            request: { headers: { "x-agent": "native" }, body: { effort: "high" } },
            permissions: [...defaultPermissions, { action: "edit", resource: "*", effect: "deny" }],
          })
          const themed = yield* agents.get(Agent.ID.make("themed"))
          expect(themed).toMatchObject({ system: "Use a theme color.", description: "Themed" })
          expect(themed?.color).toBeUndefined()
          expect(yield* agents.get(Agent.ID.make("disabled"))).toBeUndefined()
          expect(yield* agents.get(Agent.ID.make("empty"))).toBeUndefined()
          expect(yield* agents.get(Agent.ID.make(".opencode/node_modules/probe/README"))).toBeUndefined()
          expect(yield* agents.get(Agent.ID.make("plan"))).toMatchObject({ system: "Make a plan.", mode: "primary" })
        }),
      ),
    ),
  )

  it.live("substitutes Markdown prompts without changing filenames or unrelated fields", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry.message))
    return Effect.acquireUseRelease(
      Effect.sync(() => {
        const previous = {
          value: process.env.OPENCODE_TEST_AGENT_VALUE,
          missing: process.env.OPENCODE_TEST_AGENT_MISSING,
          path: process.env.OPENCODE_TEST_AGENT_PATH,
        }
        process.env.OPENCODE_TEST_AGENT_VALUE = 'line 1\n"quoted" \\path'
        process.env.OPENCODE_TEST_AGENT_PATH = "private-agent-path-value"
        delete process.env.OPENCODE_TEST_AGENT_MISSING
        return previous
      }),
      () =>
        Effect.gen(function* () {
          const tmp = yield* tmpdirScoped()
          yield* Effect.promise(async () => {
            for (const dir of ["agent/team", "agents", "mode", "modes"]) {
              await fs.mkdir(path.join(tmp.path, dir), { recursive: true })
            }
            await fs.writeFile(
              path.join(tmp.path, "agent/team/instructions.txt"),
              '  sensitive-agent-file-content\n"second" \\path  \n',
            )
            await fs.writeFile(
              path.join(tmp.path, "agent/team/reviewer.md"),
              `---
model: example/chat
request:
  headers:
    x-agent: unchanged
permissions:
  - action: edit
    resource: "*"
    effect: deny
---
File: {file:./instructions.txt}
Env: {env:OPENCODE_TEST_AGENT_VALUE}
Missing: {env:OPENCODE_TEST_AGENT_MISSING}`,
            )
            await fs.writeFile(path.join(tmp.path, "agents/fallback.txt"), "Fallback file")
            await fs.writeFile(
              path.join(tmp.path, "agents/fallback.md"),
              '---\nprompt: "{file:./fallback.txt} {env:OPENCODE_TEST_AGENT_VALUE}"\ndescription: unchanged\n---\n  \n',
            )
            await fs.writeFile(
              path.join(tmp.path, "agents/{env:OPENCODE_TEST_AGENT_PATH}.md"),
              '---\nprompt: "{file:not-read.txt}"\n---\nBody wins',
            )
            await fs.writeFile(path.join(tmp.path, "mode/plan.md"), "---\nprompt: mode fallback\n---\n")
            await fs.writeFile(
              path.join(tmp.path, "modes/other.md"),
              "Missing file: {file:{env:OPENCODE_TEST_AGENT_PATH}}",
            )
          })
          const agents = yield* Agent.Service
          const inline = new Document({
            type: "document",
            info: decode({ agents: { inline: { system: "{env:OPENCODE_TEST_AGENT_VALUE}" } } }),
          })
          yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
            Effect.provide(Config.testLayer([inline, directoryEntry(tmp.path)])),
          )

          expect(yield* agents.get(Agent.ID.make("inline"))).toMatchObject({
            system: "{env:OPENCODE_TEST_AGENT_VALUE}",
          })
          expect(yield* agents.get(Agent.ID.make("team/reviewer"))).toMatchObject({
            system:
              'File: sensitive-agent-file-content\\n\\"second\\" \\\\path\nEnv: line 1\n"quoted" \\path\nMissing: ',
            model: { providerID: "example", id: "chat" },
            request: { headers: { "x-agent": "unchanged" } },
          })
          const reviewer = yield* agents.get(Agent.ID.make("team/reviewer"))
          expect(Permission.evaluate("edit", "file.txt", reviewer!.permissions).effect).toBe("deny")
          expect(yield* agents.get(Agent.ID.make("fallback"))).toMatchObject({
            system: 'Fallback file line 1\n"quoted" \\path',
            description: "unchanged",
          })
          expect(yield* agents.get(Agent.ID.make("{env:OPENCODE_TEST_AGENT_PATH}"))).toMatchObject({
            system: "Body wins",
          })
          expect(yield* agents.get(Agent.ID.make("plan"))).toMatchObject({ system: "mode fallback", mode: "primary" })
          expect(yield* agents.get(Agent.ID.make("other"))).toMatchObject({ system: "Missing file: ", mode: "primary" })
          expect(JSON.stringify(logs)).toContain("config file reference is missing or unreadable")
          expect(JSON.stringify(logs)).not.toContain("private-agent-path-value")
          expect(JSON.stringify(logs)).not.toContain("not-read.txt")
          expect(JSON.stringify(logs)).not.toContain("sensitive-agent-file-content")
          expect(JSON.stringify(logs)).not.toContain("quoted")
        }),
      (previous) =>
        Effect.sync(() => {
          if (previous.value === undefined) delete process.env.OPENCODE_TEST_AGENT_VALUE
          else process.env.OPENCODE_TEST_AGENT_VALUE = previous.value
          if (previous.missing === undefined) delete process.env.OPENCODE_TEST_AGENT_MISSING
          else process.env.OPENCODE_TEST_AGENT_MISSING = previous.missing
          if (previous.path === undefined) delete process.env.OPENCODE_TEST_AGENT_PATH
          else process.env.OPENCODE_TEST_AGENT_PATH = previous.path
        }),
    ).pipe(Effect.provide(Logger.layer([logger])))
  })

  it.live("subscribes and waits for prompt watches before reading referenced files", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry))
    return Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const agentsDirectory = path.join(tmp.path, "agents")
          const promptsDirectory = path.join(tmp.path, "private-prompt-files")
          const markdown = path.join(agentsDirectory, "reviewer.md")
          const prompt = path.join(promptsDirectory, "secret-prompt-01.txt")
          yield* Effect.promise(async () => {
            await fs.mkdir(agentsDirectory, { recursive: true })
            await fs.mkdir(promptsDirectory, { recursive: true })
            await fs.writeFile(prompt, "INITIAL_PRIVATE_CONTENT")
            await fs.writeFile(markdown, "Prompt: {file:../private-prompt-files/secret-prompt-01.txt}")
          })

          const agents = yield* Agent.Service
          const watcher = yield* Watcher.Test
          const filesystem = yield* FSUtil.Service
          const baseWatcher = yield* Watcher.Service
          const watchRequested = yield* Deferred.make<void>()
          const allowWatcher = yield* Deferred.make<void>()
          const readStarted = yield* Deferred.make<void>()
          const allowRead = yield* Deferred.make<void>()
          let holdWatcher = true
          let holdRead = true
          const delayedWatcher = Watcher.Service.of({
            subscribe: (input, onReady) => {
              if (input.path !== prompt || !holdWatcher) return baseWatcher.subscribe(input, onReady)
              holdWatcher = false
              return Effect.gen(function* () {
                yield* Deferred.succeed(watchRequested, undefined)
                yield* Deferred.await(allowWatcher)
                return yield* baseWatcher.subscribe(input, onReady)
              })
            },
          })
          const delayedFilesystem: FSUtil.Interface = {
            ...filesystem,
            readFileString: (filepath) => {
              if (filepath !== prompt || !holdRead) return filesystem.readFileString(filepath)
              holdRead = false
              return Effect.gen(function* () {
                const content = yield* filesystem.readFileString(filepath)
                yield* Deferred.succeed(readStarted, undefined)
                yield* Deferred.await(allowRead)
                return content
              })
            },
          }
          const plugin = yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
            Effect.provide(Config.testLayer([directoryEntry(tmp.path)])),
            Effect.provideService(FSUtil.Service, delayedFilesystem),
            Effect.provideService(Watcher.Service, delayedWatcher),
            Effect.forkScoped({ startImmediately: true }),
          )

          expect(
            yield* Effect.race(
              Deferred.await(watchRequested).pipe(Effect.as("watch")),
              Deferred.await(readStarted).pipe(Effect.as("read")),
            ),
          ).toBe("watch")
          yield* Effect.sleep("50 millis")
          expect(yield* Deferred.isDone(readStarted)).toBe(false)

          yield* Effect.promise(() => fs.writeFile(prompt, "UPDATED_DURING_SETUP"))
          yield* watcher.emit({ type: "update", path: prompt })
          yield* Deferred.succeed(allowWatcher, undefined)
          yield* waitUntil(Deferred.isDone(readStarted))
          expect(yield* watcher.subscriptions()).toContainEqual({ path: prompt, type: "file", sensitive: true })
          yield* Deferred.succeed(allowRead, undefined)
          yield* Fiber.join(plugin)
          yield* waitUntil(
            agents
              .get(Agent.ID.make("reviewer"))
              .pipe(Effect.map((agent) => agent?.system === "Prompt: UPDATED_DURING_SETUP")),
          )
          expect((yield* agents.get(Agent.ID.make("reviewer")))?.system).toBe("Prompt: UPDATED_DURING_SETUP")

          const output = JSON.stringify(logs)
          expect(output).not.toContain("UPDATED_DURING_SETUP")
          expect(output).not.toContain("INITIAL_PRIVATE_CONTENT")
          expect(output).not.toContain("secret-prompt-01.txt")
          expect(output).not.toContain("private-prompt-files")
        }).pipe(Effect.provide(Logger.layer([logger]))),
      ),
    )
  })

  it.live("watches external targets of dangling in-tree prompt symlinks", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry))
    return Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const agentsDirectory = path.join(tmp.path, "agents")
          const privateDirectory = path.join(tmp.path, "private-prompt-files")
          const markdown = path.join(agentsDirectory, "reviewer.md")
          const link = path.join(agentsDirectory, "dangling.txt")
          const middle = path.join(privateDirectory, "middle-link.txt")
          const target = path.join(privateDirectory, "future-prompt.txt")
          yield* Effect.promise(async () => {
            await fs.mkdir(agentsDirectory, { recursive: true })
            await fs.mkdir(privateDirectory, { recursive: true })
            await fs.symlink(middle, link, process.platform === "win32" ? "file" : undefined)
            await fs.symlink(target, middle, process.platform === "win32" ? "file" : undefined)
            await fs.writeFile(markdown, "Prompt: {file:./dangling.txt}")
          })

          const agents = yield* Agent.Service
          const config = yield* Config.Test
          const watcher = yield* Watcher.Test
          let reloads = 0
          yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          const agentID = Agent.ID.make("reviewer")
          expect((yield* agents.get(agentID))?.system).toBe("Prompt: ")
          const subscriptions = yield* watcher.subscriptions()
          expect(subscriptions).toContainEqual({ path: middle, type: "file", sensitive: true })
          expect(subscriptions).toContainEqual({ path: target, type: "file", sensitive: true })
          expect(subscriptions).not.toContainEqual(expect.objectContaining({ path: link }))

          yield* Effect.promise(() => fs.writeFile(target, "DANGLING_TARGET_CONTENT"))
          yield* watcher.emit({ type: "create", path: target })
          yield* waitUntil(
            agents.get(agentID).pipe(Effect.map((agent) => agent?.system === "Prompt: DANGLING_TARGET_CONTENT")),
          )
          expect(reloads).toBe(1)

          yield* Effect.promise(() => fs.rm(markdown))
          yield* config.emitChange({ type: "delete", path: markdown })
          yield* waitUntil(agents.get(agentID).pipe(Effect.map((agent) => agent === undefined)))
          const afterRemoval = reloads
          yield* watcher.emit({ type: "update", path: target })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(afterRemoval)

          const output = JSON.stringify(logs)
          expect(output).not.toContain("DANGLING_TARGET_CONTENT")
          expect(output).not.toContain("private-prompt-files")
          expect(output).not.toContain("middle-link.txt")
          expect(output).not.toContain("future-prompt.txt")
        }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)])), Effect.provide(Logger.layer([logger]))),
      ),
    )
  })

  it.live("revalidates an external symlink retargeted while its watch starts", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry))
    return Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const agentsDirectory = path.join(tmp.path, "agents")
          const privateDirectory = path.join(tmp.path, "private-prompt-files")
          const markdown = path.join(agentsDirectory, "reviewer.md")
          const link = path.join(privateDirectory, "current.txt")
          const first = path.join(privateDirectory, "first.txt")
          const second = path.join(privateDirectory, "second.txt")
          yield* Effect.promise(async () => {
            await fs.mkdir(agentsDirectory, { recursive: true })
            await fs.mkdir(privateDirectory, { recursive: true })
            await fs.writeFile(first, "FIRST_TARGET_CONTENT")
            await fs.writeFile(second, "SECOND_TARGET_CONTENT")
            await fs.symlink(first, link, process.platform === "win32" ? "file" : undefined)
            await fs.writeFile(markdown, "Prompt: {file:../private-prompt-files/current.txt}")
          })

          const agents = yield* Agent.Service
          const watcher = yield* Watcher.Test
          const baseWatcher = yield* Watcher.Service
          const filesystem = yield* FSUtil.Service
          const watchRequested = yield* Deferred.make<void>()
          const allowWatcher = yield* Deferred.make<void>()
          const readStarted = yield* Deferred.make<void>()
          const allowRead = yield* Deferred.make<void>()
          let holdWatcher = true
          let holdRead = true
          const delayedWatcher = Watcher.Service.of({
            subscribe: (input, onReady) => {
              if (input.path !== link || !holdWatcher) return baseWatcher.subscribe(input, onReady)
              holdWatcher = false
              return Effect.gen(function* () {
                yield* Deferred.succeed(watchRequested, undefined)
                yield* Deferred.await(allowWatcher)
                return yield* baseWatcher.subscribe(input, onReady)
              })
            },
          })
          const delayedFilesystem: FSUtil.Interface = {
            ...filesystem,
            readFileString: (filepath) => {
              if (filepath !== link || !holdRead) return filesystem.readFileString(filepath)
              holdRead = false
              return Effect.gen(function* () {
                const content = yield* filesystem.readFileString(filepath)
                yield* Deferred.succeed(readStarted, undefined)
                yield* Deferred.await(allowRead)
                return content
              })
            },
          }
          let reloads = 0
          const plugin = yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          ).pipe(
            Effect.provide(Config.testLayer([directoryEntry(tmp.path)])),
            Effect.provideService(FSUtil.Service, delayedFilesystem),
            Effect.provideService(Watcher.Service, delayedWatcher),
            Effect.forkScoped({ startImmediately: true }),
          )

          expect(
            yield* Effect.race(
              Deferred.await(watchRequested).pipe(Effect.as("watch")),
              Deferred.await(readStarted).pipe(Effect.as("read")),
            ),
          ).toBe("watch")
          yield* Effect.sleep("50 millis")
          expect(yield* Deferred.isDone(readStarted)).toBe(false)

          yield* Effect.promise(async () => {
            await fs.unlink(link)
            await fs.symlink(second, link, process.platform === "win32" ? "file" : undefined)
          })
          yield* watcher.emit({ type: "update", path: link })
          yield* Deferred.succeed(allowWatcher, undefined)
          yield* waitUntil(Deferred.isDone(readStarted))
          expect(yield* watcher.subscriptions()).toContainEqual({ path: second, type: "file", sensitive: true })
          yield* Deferred.succeed(allowRead, undefined)
          yield* Fiber.join(plugin)

          const agentID = Agent.ID.make("reviewer")
          yield* waitUntil(
            agents.get(agentID).pipe(Effect.map((agent) => agent?.system === "Prompt: SECOND_TARGET_CONTENT")),
          )
          expect((yield* agents.get(agentID))?.system).toBe("Prompt: SECOND_TARGET_CONTENT")
          expect(reloads).toBe(0)

          yield* Effect.promise(() => fs.writeFile(second, "SECOND_TARGET_UPDATED"))
          yield* watcher.emit({ type: "update", path: second })
          yield* waitUntil(
            agents.get(agentID).pipe(Effect.map((agent) => agent?.system === "Prompt: SECOND_TARGET_UPDATED")),
          )
          expect(reloads).toBe(1)

          const afterRetarget = reloads
          yield* watcher.emit({ type: "update", path: first })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(afterRetarget)

          const output = JSON.stringify(logs)
          expect(output).not.toContain("FIRST_TARGET_CONTENT")
          expect(output).not.toContain("SECOND_TARGET_CONTENT")
          expect(output).not.toContain("SECOND_TARGET_UPDATED")
          expect(output).not.toContain("first.txt")
          expect(output).not.toContain("second.txt")
        }).pipe(Effect.provide(Logger.layer([logger]))),
      ),
    )
  })

  it.live("bounds prompt symlink loops and refreshes when a loop is repaired", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry))
    return Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const agentsDirectory = path.join(tmp.path, "agents")
          const privateDirectory = path.join(tmp.path, "private-prompt-files")
          const markdown = path.join(agentsDirectory, "reviewer.md")
          const inTreeLink = path.join(agentsDirectory, "loop.txt")
          const outsideLink = path.join(privateDirectory, "loop-target.txt")
          const recovered = path.join(privateDirectory, "recovered.txt")
          yield* Effect.promise(async () => {
            await fs.mkdir(agentsDirectory, { recursive: true })
            await fs.mkdir(privateDirectory, { recursive: true })
            await fs.symlink(outsideLink, inTreeLink, process.platform === "win32" ? "file" : undefined)
            await fs.symlink(inTreeLink, outsideLink, process.platform === "win32" ? "file" : undefined)
            await fs.writeFile(markdown, "Prompt: {file:./loop.txt}")
          })

          const agents = yield* Agent.Service
          const config = yield* Config.Test
          const watcher = yield* Watcher.Test
          let reloads = 0
          yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          const agentID = Agent.ID.make("reviewer")
          expect((yield* agents.get(agentID))?.system).toBe("Prompt: ")
          expect(yield* watcher.subscriptions()).toContainEqual({ path: outsideLink, type: "file", sensitive: true })
          expect(yield* watcher.subscriptions()).not.toContainEqual(expect.objectContaining({ path: inTreeLink }))

          yield* Effect.promise(async () => {
            await fs.writeFile(recovered, "RECOVERED_FROM_LOOP")
            await fs.unlink(outsideLink)
            await fs.symlink(recovered, outsideLink, process.platform === "win32" ? "file" : undefined)
          })
          yield* watcher.emit({ type: "update", path: outsideLink })
          yield* waitUntil(
            agents.get(agentID).pipe(Effect.map((agent) => agent?.system === "Prompt: RECOVERED_FROM_LOOP")),
          )
          expect(reloads).toBe(1)

          yield* Effect.promise(() => fs.rm(markdown))
          yield* config.emitChange({ type: "delete", path: markdown })
          yield* waitUntil(agents.get(agentID).pipe(Effect.map((agent) => agent === undefined)))
          const afterRemoval = reloads
          yield* watcher.emit({ type: "update", path: outsideLink })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(afterRemoval)

          const output = JSON.stringify(logs)
          expect(output).not.toContain("RECOVERED_FROM_LOOP")
          expect(output).not.toContain("private-prompt-files")
          expect(output).not.toContain("loop-target.txt")
          expect(output).not.toContain("recovered.txt")
        }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)])), Effect.provide(Logger.layer([logger]))),
      ),
    )
  })

  it.live("watches external prompt files, refreshes them, and releases stale watches", () => {
    const logs: unknown[] = []
    const logger = Logger.map(Logger.formatStructured, (entry) => logs.push(entry))
    return Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const agentsDirectory = path.join(tmp.path, "agents")
          const promptsDirectory = path.join(tmp.path, "prompts")
          const privateDirectory = path.join(tmp.path, "private-prompt-files")
          const markdown = path.join(agentsDirectory, "reviewer.md")
          const relative = path.join(promptsDirectory, "relative.txt")
          const absolute = path.join(privateDirectory, "absolute.txt")
          const later = path.join(promptsDirectory, "later.txt")
          const inTree = path.join(agentsDirectory, "in-tree.txt")
          const fallbackMarkdown = path.join(agentsDirectory, "fallback.md")
          const fallbackPrompt = path.join(promptsDirectory, "fallback.txt")
          const second = path.join(promptsDirectory, "second.txt")
          yield* Effect.promise(async () => {
            await fs.mkdir(agentsDirectory, { recursive: true })
            await fs.mkdir(promptsDirectory, { recursive: true })
            await fs.mkdir(privateDirectory, { recursive: true })
            await fs.writeFile(relative, "RELATIVE_PRIVATE_CONTENT")
            await fs.writeFile(absolute, "ABSOLUTE_PRIVATE_CONTENT")
            await fs.writeFile(inTree, "IN_TREE_CONTENT")
            await fs.writeFile(fallbackPrompt, "FALLBACK_PRIVATE_CONTENT")
            await fs.writeFile(
              markdown,
              `External relative: {file:../prompts/relative.txt}\nExternal absolute: {file:${absolute}}\nMissing: {file:../prompts/later.txt}\nIn-tree: {file:./in-tree.txt}`,
            )
            await fs.writeFile(fallbackMarkdown, '---\nprompt: "{file:../prompts/fallback.txt}"\n---\n  \n')
          })

          const agents = yield* Agent.Service
          const config = yield* Config.Test
          const watcher = yield* Watcher.Test
          let reloads = 0
          yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          const agentID = Agent.ID.make("reviewer")
          const system = () => agents.get(agentID).pipe(Effect.map((agent) => agent?.system ?? ""))
          const waitFor = (text: string) => waitUntil(system().pipe(Effect.map((value) => value.includes(text))))
          const loaded = yield* system()
          expect(loaded).toContain("RELATIVE_PRIVATE_CONTENT")
          expect(loaded).toContain("ABSOLUTE_PRIVATE_CONTENT")
          expect(loaded).toContain("IN_TREE_CONTENT")
          expect(loaded).toContain("Missing: ")
          expect(yield* agents.get(Agent.ID.make("fallback"))).toMatchObject({ system: "FALLBACK_PRIVATE_CONTENT" })

          const subscriptions = yield* watcher.subscriptions()
          expect(subscriptions).toContainEqual({ path: relative, type: "file", sensitive: true })
          expect(subscriptions).toContainEqual({ path: absolute, type: "file", sensitive: true })
          expect(subscriptions).toContainEqual({ path: later, type: "file", sensitive: true })
          expect(subscriptions).toContainEqual({ path: fallbackPrompt, type: "file", sensitive: true })
          expect(subscriptions).not.toContainEqual(expect.objectContaining({ path: inTree }))

          yield* Effect.promise(() => fs.writeFile(relative, "RELATIVE_UPDATED"))
          yield* watcher.emit({ type: "update", path: relative })
          yield* waitFor("RELATIVE_UPDATED")
          yield* Effect.promise(() => fs.writeFile(relative, "RELATIVE_UPDATED_AGAIN"))
          yield* watcher.emit({ type: "update", path: relative })
          yield* waitFor("RELATIVE_UPDATED_AGAIN")
          yield* Effect.promise(() => fs.unlink(relative))
          yield* watcher.emit({ type: "delete", path: relative })
          yield* waitUntil(system().pipe(Effect.map((value) => !value.includes("RELATIVE_UPDATED"))))

          yield* Effect.promise(() => fs.writeFile(later, "CREATED_LATER"))
          yield* watcher.emit({ type: "create", path: later })
          yield* waitFor("CREATED_LATER")
          yield* Effect.promise(() => fs.writeFile(absolute, "ABSOLUTE_UPDATED"))
          yield* watcher.emit({ type: "update", path: absolute })
          yield* waitFor("ABSOLUTE_UPDATED")

          yield* Effect.promise(() => fs.writeFile(inTree, "IN_TREE_UPDATED"))
          yield* config.emitChange({ type: "update", path: inTree })
          yield* waitFor("IN_TREE_UPDATED")

          yield* Effect.promise(async () => {
            await fs.writeFile(second, "SECOND_REFERENCE")
            await fs.writeFile(markdown, "Changed reference: {file:../prompts/second.txt}")
          })
          yield* config.emitChange({ type: "update", path: markdown })
          yield* waitFor("SECOND_REFERENCE")
          expect(reloads).toBe(7)

          const beforeStaleEvents = reloads
          yield* watcher.emit({ type: "update", path: relative })
          yield* watcher.emit({ type: "update", path: absolute })
          yield* watcher.emit({ type: "update", path: later })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(beforeStaleEvents)

          yield* Effect.promise(() => fs.rm(markdown))
          yield* config.emitChange({ type: "delete", path: markdown })
          yield* waitUntil(agents.get(agentID).pipe(Effect.map((agent) => agent === undefined)))
          const afterRemoval = reloads
          yield* watcher.emit({ type: "update", path: second })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(afterRemoval)

          yield* Effect.promise(() => fs.rm(fallbackMarkdown))
          yield* config.emitChange({ type: "delete", path: fallbackMarkdown })
          yield* waitUntil(agents.get(Agent.ID.make("fallback")).pipe(Effect.map((agent) => agent === undefined)))
          const afterFallbackRemoval = reloads
          yield* watcher.emit({ type: "update", path: fallbackPrompt })
          yield* Effect.sleep("200 millis")
          expect(reloads).toBe(afterFallbackRemoval)

          const output = JSON.stringify(logs)
          expect(output).not.toContain("RELATIVE_PRIVATE_CONTENT")
          expect(output).not.toContain("ABSOLUTE_PRIVATE_CONTENT")
          expect(output).not.toContain("IN_TREE_CONTENT")
          expect(output).not.toContain("CREATED_LATER")
          expect(output).not.toContain("SECOND_REFERENCE")
          expect(output).not.toContain("FALLBACK_PRIVATE_CONTENT")
          expect(output).not.toContain("private-prompt-files")
          expect(output).not.toContain("relative.txt")
          expect(output).not.toContain("absolute.txt")
          expect(output).not.toContain("later.txt")
          expect(output).not.toContain("second.txt")
          expect(output).not.toContain("fallback.txt")
        }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)])), Effect.provide(Logger.layer([logger]))),
      ),
    )
  })

  it.live("reads agent files that use V2 fields as V2", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          yield* Effect.promise(async () => {
            await fs.mkdir(path.join(tmp.path, "agents"), { recursive: true })
            await fs.writeFile(
              path.join(tmp.path, "agents", "reviewer.md"),
              `---
name: named
description: Named reviewer
permissions:
  - action: edit
    resource: "*"
    effect: deny
---
Review only.`,
            )
            await fs.writeFile(
              path.join(tmp.path, "agents", "mixed.md"),
              `---
tools:
  shell: false
permissions:
  - action: edit
    resource: "*"
    effect: deny
---
Mixed fields.`,
            )
          })
          const agents = yield* Agent.Service

          yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
            Effect.provide(Config.testLayer([directoryEntry(tmp.path)])),
          )

          const named = yield* agents.get(Agent.ID.make("named"))
          expect(named).toMatchObject({
            description: "Named reviewer",
            permissions: [...defaultPermissions, { action: "edit", resource: "*", effect: "deny" }],
          })
          expect(named?.request.body).toEqual({})
          const mixed = yield* agents.get(Agent.ID.make("mixed"))
          expect(mixed).toMatchObject({
            permissions: [...defaultPermissions, { action: "edit", resource: "*", effect: "deny" }],
          })
          expect(mixed?.request.body).toEqual({})
        }),
      ),
    ),
  )

  for (const testCase of sourceCases()) {
    it.effect(`rebuilds agents when a source file is ${testCase.name}`, () =>
      Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
        Effect.flatMap((tmp) =>
          Effect.gen(function* () {
            const directory = path.join(tmp.path, testCase.source)
            yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))
            yield* testCase.prepare(directory)

            const agents = yield* Agent.Service
            const bus = yield* Bus.Service
            const configTest = yield* Config.Test
            yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) }))

            // Verify inside the subscription so the update event is a read barrier:
            // committed state must be visible at event delivery time.
            let received = 0
            const changed = yield* bus.subscribe(Agent.Event.Updated).pipe(
              Stream.take(1),
              Stream.tap(() => Effect.sync(() => received++)),
              Stream.mapEffect(() => testCase.verify(agents)),
              Stream.runDrain,
              Effect.forkScoped({ startImmediately: true }),
            )
            yield* Effect.yieldNow

            const updates = yield* testCase.mutate(directory)
            yield* Effect.forEach(updates, (update) => configTest.emitChange(update), { discard: true })
            yield* advance(() => received === 1)
            yield* Fiber.join(changed)
          }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)]))),
        ),
      ),
    )
  }

  it.effect("coalesces updates inside the debounce window into one rebuild", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const directory = path.join(tmp.path, "agents")
          yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))

          const agents = yield* Agent.Service
          const configTest = yield* Config.Test
          let reloads = 0
          yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )
          yield* Effect.yieldNow

          yield* Effect.promise(() => fs.writeFile(path.join(directory, "reviewer.md"), "Review once"))
          yield* configTest.emitChange({ type: "create", path: path.join(directory, "reviewer.md") })
          yield* configTest.emitChange({ type: "update", path: path.join(directory, "reviewer.md") })
          yield* configTest.emitChange({ type: "update", path: path.join(directory, "reviewer.md") })
          yield* advance(() => reloads >= 1)
          expect(reloads).toBe(1)

          yield* Effect.promise(() => fs.writeFile(path.join(directory, "reviewer.md"), "Review twice"))
          yield* configTest.emitChange({ type: "update", path: path.join(directory, "reviewer.md") })
          yield* advance(() => reloads >= 2)
          expect(reloads).toBe(2)
          expect(yield* agents.get(Agent.ID.make("reviewer"))).toMatchObject({ system: "Review twice" })
        }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)]))),
      ),
    ),
  )

  it.effect("rebuilds on a config update published immediately after startup", () =>
    Effect.gen(function* () {
      const agents = yield* Agent.Service
      const bus = yield* Bus.Service
      let reloads = 0
      // No directory entries, so startup has no filesystem hop that could hide a late subscription.
      yield* ConfigAgentPlugin.Plugin.effect(
        host({
          agent: {
            ...agentHost(agents),
            reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
          },
          event: { subscribe: () => bus.subscribe(Event.Updated) },
        }),
      )

      // Published in the same fiber step as startup: the subscription must
      // already be open when the plugin effect returns.
      yield* bus.publish(Event.Updated, {})
      yield* advance(() => reloads >= 1)
      expect(reloads).toBe(1)
    }).pipe(Effect.provide(Config.testLayer([]))),
  )

  it.effect("ignores updates outside agent source directories", () =>
    Effect.acquireDisposable(Effect.promise(() => tmpdir())).pipe(
      Effect.flatMap((tmp) =>
        Effect.gen(function* () {
          const directory = path.join(tmp.path, "agents")
          yield* Effect.promise(() => fs.mkdir(directory, { recursive: true }))

          const agents = yield* Agent.Service
          const configTest = yield* Config.Test
          let reloads = 0
          yield* ConfigAgentPlugin.Plugin.effect(
            host({
              agent: {
                ...agentHost(agents),
                reload: () => agents.reload().pipe(Effect.tap(() => Effect.sync(() => reloads++))),
              },
            }),
          )

          yield* configTest.emitChange({ type: "create", path: path.join(tmp.path, "commands", "review.md") })
          yield* configTest.emitChange({ type: "update", path: path.join(tmp.path, "opencode.json") })
          yield* drain
          expect(reloads).toBe(0)

          // The feed stays live after unrelated updates.
          yield* Effect.promise(() => fs.writeFile(path.join(directory, "reviewer.md"), "Review related"))
          yield* configTest.emitChange({ type: "create", path: path.join(directory, "reviewer.md") })
          yield* advance(() => reloads >= 1)
          expect(yield* agents.get(Agent.ID.make("reviewer"))).toMatchObject({ system: "Review related" })
        }).pipe(Effect.provide(Config.testLayer([directoryEntry(tmp.path)]))),
      ),
    ),
  )
})

function loadMarkdownAgent(frontmatter: string) {
  return Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const fs = yield* FSUtil.Service
    yield* fs.makeDirectory(path.join(tmp.path, "agents"))
    yield* fs.writeFileString(
      path.join(tmp.path, "agents", "reviewer.md"),
      `---\n${frontmatter}\n---\nReview carefully.`,
    )
    const agents = yield* Agent.Service
    yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
      Effect.provide(Config.testLayer([directoryEntry(tmp.path)])),
    )
    const agent = yield* agents.get(Agent.ID.make("reviewer"))
    if (!agent) throw new Error("expected configured Markdown agent")
    expect(agent.system).toBe("Review carefully.")
    return agent
  })
}

function directoryEntry(directory: string) {
  return new Directory({ type: "directory", path: AbsolutePath.make(directory) })
}

function sourceCases() {
  return [
    {
      name: "created in a legacy modes directory",
      source: "modes",
      prepare: () => Effect.void,
      mutate: (directory: string) =>
        Effect.promise(async () => {
          const file = path.join(directory, "plan.md")
          await fs.writeFile(file, "Make a plan")
          return [{ type: "create" as const, path: file }]
        }),
      verify: (agents: Agent.Interface) =>
        Effect.gen(function* () {
          expect(yield* agents.get(Agent.ID.make("plan"))).toMatchObject({ system: "Make a plan", mode: "primary" })
        }),
    },
    {
      name: "updated",
      source: "agents",
      prepare: (directory: string) =>
        Effect.promise(() => fs.writeFile(path.join(directory, "reviewer.md"), "Review first")),
      mutate: (directory: string) =>
        Effect.promise(async () => {
          const file = path.join(directory, "reviewer.md")
          await fs.writeFile(file, "Review updated")
          return [{ type: "update" as const, path: file }]
        }),
      verify: (agents: Agent.Interface) =>
        Effect.gen(function* () {
          expect(yield* agents.get(Agent.ID.make("reviewer"))).toMatchObject({ system: "Review updated" })
        }),
    },
    {
      name: "updated referenced file",
      source: "agents",
      prepare: (directory: string) =>
        Effect.promise(async () => {
          await fs.writeFile(path.join(directory, "reviewer.md"), "{file:./prompt.txt}")
          await fs.writeFile(path.join(directory, "prompt.txt"), "Review first")
        }),
      mutate: (directory: string) =>
        Effect.promise(async () => {
          const file = path.join(directory, "prompt.txt")
          await fs.writeFile(file, "Review updated reference")
          return [{ type: "update" as const, path: file }]
        }),
      verify: (agents: Agent.Interface) =>
        Effect.gen(function* () {
          expect(yield* agents.get(Agent.ID.make("reviewer"))).toMatchObject({ system: "Review updated reference" })
        }),
    },
    {
      name: "renamed",
      source: "agents",
      prepare: (directory: string) =>
        Effect.promise(() => fs.writeFile(path.join(directory, "reviewer.md"), "Review renamed")),
      mutate: (directory: string) =>
        Effect.promise(async () => {
          const previous = path.join(directory, "reviewer.md")
          const next = path.join(directory, "release.md")
          await fs.rename(previous, next)
          return [
            { type: "delete" as const, path: previous },
            { type: "create" as const, path: next },
          ]
        }),
      verify: (agents: Agent.Interface) =>
        Effect.gen(function* () {
          expect(yield* agents.get(Agent.ID.make("reviewer"))).toBeUndefined()
          expect(yield* agents.get(Agent.ID.make("release"))).toMatchObject({ system: "Review renamed" })
        }),
    },
  ] as const
}

function loadHomePermissions(home: string) {
  return Effect.gen(function* () {
    const agents = yield* Agent.Service
    const build = Agent.ID.make("build")
    yield* agents.transform((editor) => editor.update(build, () => {}))
    const entries = [
      new Document({
        type: "document",
        info: decode(
          migrateV1({
            permission: {
              external_directory: {
                "~/p/**": "allow",
                "~\\private\\*": "deny",
                "~other\\*": "deny",
                "/some/~/path": "deny",
                "$HOMELESS/**": "deny",
              },
              read: {
                "*": "allow",
                "~\\secret\\*": "deny",
              },
              edit: {
                "*": "allow",
                "~\\locked\\*": "deny",
              },
              bash: {
                "$HOME/private/**": "deny",
              },
            },
            agent: {
              build: {
                permission: {
                  external_directory: {
                    "$HOME/cache/**": "deny",
                    "$HOME\\envback\\*": "deny",
                  },
                },
              },
            },
          }),
        ),
      }),
    ]

    yield* ConfigAgentPlugin.Plugin.effect(host({ agent: agentHost(agents) })).pipe(
      Effect.provide(Config.testLayer(entries)),
      Effect.provideService(Global.Service, Global.Service.of({ ...Global.make(), home })),
    )

    const agent = yield* agents.get(build)
    if (!agent) throw new Error("expected configured build agent")
    return agent.permissions
  })
}
