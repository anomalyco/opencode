import { describe, expect, test } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { drain } from "./lib/clock"
import { App } from "@opencode/core/app"
import { Config } from "@opencode/core/config"
import { Flag } from "@opencode/core/flag"
import { FlagResolve } from "@opencode/core/flag/resolve"
import { Document, Event, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { ConfigFlag } from "@opencode/schema/config/flag"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Effect, Layer, Record, Stream } from "effect"
import { testEffect } from "./lib/effect"

const typeGuards = () => {
  // @ts-expect-error Flag.enabled requires Flag.Service in context
  Flag.enabled("full_codemode") satisfies Effect.Effect<boolean, never, never>
  // @ts-expect-error Flag.all requires Flag.Service in context
  Flag.all satisfies Effect.Effect<Record<Flag.Key, Flag.State>, never, never>
  // @ts-expect-error A location node using App.Service must declare App.node in deps
  makeLocationNode({ service: App.Service, layer: Layer.effect(App.Service, App.Service), deps: [] })
  makeLocationNode({ service: App.Service, layer: Layer.effect(App.Service, App.Service), deps: [App.node] })
}
void typeGuards

const document = (experimental?: ConstructorParameters<typeof ConfigExperimental.Info>[0]) =>
  new Document({
    type: "document",
    info: new Info(experimental === undefined ? {} : { experimental: new ConfigExperimental.Info(experimental) }),
  })

// Build defaults and both wildcards leave opt-in flags off.
const every = (state: Flag.State): Record<Flag.Key, Flag.State> => ({
  ...Record.map(ConfigFlag.registry, () => state),
  full_codemode: { enabled: true, source: state.source },
  todo: { enabled: false, source: "default" },
  durable_interactions: { enabled: false, source: "default" },
  model_speeds: { enabled: false, source: "default" },
  remote_gui_plugins: { enabled: false, source: "default" },
})

describe("Flag.resolve", () => {
  test.each([
    ["local", true],
    ["dev", true],
    ["latest", false],
    ["unknown", false],
  ] as const)("applies %s build defaults", (channel, enabled) => {
    expect(Flag.resolve({ entries: [], channel })).toEqual(every({ enabled, source: "default" }))
  })

  test.each(["todo", "model_speeds", "remote_gui_plugins", "durable_interactions"] as const)(
    "%s is opt-in only: on only when named in OPENCODE_FLAGS or experimental.%s",
    (key) => {
      expect(Flag.resolve({ entries: [], channel: "dev", overrides: "all" })[key]).toEqual({
        enabled: false,
        source: "default",
      })
      expect(Flag.resolve({ entries: [], channel: "latest", overrides: key })[key]).toEqual({
        enabled: true,
        source: "env",
      })
      expect(Flag.resolve({ entries: [document({ [key]: true })], channel: "latest" })[key]).toEqual({
        enabled: true,
        source: "config",
      })
    },
  )

  test("full_codemode defaults to all models in local/dev and supported families in releases", () => {
    const model = (id: string, family?: string) => ({
      ...Model.Info.default(Provider.ID.make("openrouter"), Model.ID.make(id)),
      ...(family ? { family: Model.Family.make(family) } : {}),
    })
    const on = (
      channel: string,
      target?: Model.Info,
      value?: boolean | Readonly<Record<string, boolean>>,
      overrides?: string,
    ) =>
      FlagResolve.fullCodeMode(
        {
          entries: value === undefined ? [] : [document({ full_codemode: value })],
          channel,
          overrides,
        },
        target,
      )
    const grok = model("x-ai/grok-4.7", "grok")
    const gpt = model("openai/gpt-6.2-sol", "gpt-sol")

    // Channel defaults.
    expect([on("local", grok), on("dev", grok), on("dev"), on("latest")]).toEqual([true, true, true, false])
    for (const [id, family] of [
      ["claude-opus-5-6", "claude-opus"],
      ["duo-chat-opus-5-5", "claude-opus"],
      ["gpt-6.3-astra", "gpt-astra"],
      ["kimi-k3.1-pro", "kimi-pro"],
      ["minimax-m3", "minimax-m"],
      ["glm-5.3", "glm"],
      ["deepseek-v4.1-flash", "deepseek-flash"],
      ["bedrock/anthropic.claude_opus_5_6", undefined],
      ["claude-opus-5-6-m1", undefined],
      ["sonnet-5.6", undefined],
      ["fable-5.2", undefined],
      ["k3.2-flash", undefined],
      ["glm5.3-flash", undefined],
      ["deepseekv4.1-flash", undefined],
      ["kimik31", undefined],
    ] as const) {
      expect(on("latest", model(id, family))).toBe(true)
    }
    for (const [id, family] of [
      ["claude-3-7-sonnet", "claude-sonnet"],
      ["claude_3_7_sonnet", undefined],
      ["qwen3.8-27b-fable", undefined],
      ["deepseek-tng-r1t2-chimera", undefined],
      ["deepseekv3", undefined],
      ["gpt-4o", "gpt"],
      ["gpt-oss-120b", "gpt-oss"],
      ["kimi-k2.5", "kimi"],
      ["minimax-m2.5", "minimax-m"],
      ["glm-4.7", "glm"],
      ["deepseek-v3.2", "deepseek"],
      ["deepseek-r1", "deepseek-r"],
      ["deepseek-chat", "deepseek"],
      ["deepseek-reasoner", "deepseek"],
      ["gemini-4-neon", "gemini"],
      ["grok-4.7", "grok"],
      ["qwen4-max", undefined],
    ] as const) {
      expect(on("latest", model(id, family))).toBe(false)
    }

    // Explicit booleans, all_flags, and OPENCODE_FLAGS win for every model.
    expect([on("latest", grok, true), on("dev", gpt, false)]).toEqual([true, false])
    expect(FlagResolve.fullCodeMode({ entries: [document({ all_flags: true })], channel: "latest" }, grok)).toBe(true)
    expect(on("latest", grok, { "grok-*": false }, "full_codemode")).toBe(true)
    expect(on("latest", grok, false, "all")).toBe(true)
    expect(on("dev", gpt, true, "-full_codemode")).toBe(false)

    // Per-model glob maps keep the global flag on, use last-match-wins, and fall back to the channel default.
    expect(
      Flag.resolve({ entries: [document({ full_codemode: { "grok-*": true } })], channel: "latest" }).full_codemode,
    ).toEqual({
      enabled: true,
      source: "config",
    })
    expect(on("latest", grok, { "grok-*": true })).toBe(true)
    expect(on("latest", grok, { "openrouter/*": true, "grok-4.7": false })).toBe(false)
    expect(on("latest", gpt, { "*": false, "gpt-*": true })).toBe(true)
    expect(on("latest", gpt, { "gpt-*": true, "*": false })).toBe(false)
    // Aliased custom-provider models also match by their underlying modelID.
    const aliased = { ...model("my-fast-model"), modelID: Model.ID.make("claude-sonnet-5-6") }
    expect([on("latest", aliased), on("latest", aliased, { "claude-*": false })]).toEqual([true, false])
    expect([
      on("dev", grok, { "gpt-*": false }),
      on("latest", grok, { "gpt-*": false }),
      on("latest", gpt, { "grok-*": true }),
    ]).toEqual([true, false, true])
  })

  test.each(["codemode_repl", "sqlite_fts", "mcp_apps", "codemode_agents"] as const)(
    "%s defaults to on in local and dev builds, off in releases, and follows overrides and wildcards",
    (key) => {
      expect(Flag.resolve({ entries: [], channel: "local" })[key]).toEqual({
        enabled: true,
        source: "default",
      })
      expect(Flag.resolve({ entries: [], channel: "dev" })[key]).toEqual({
        enabled: true,
        source: "default",
      })
      expect(Flag.resolve({ entries: [], channel: "latest" })[key]).toEqual({
        enabled: false,
        source: "default",
      })
      expect(Flag.resolve({ entries: [], channel: "latest", overrides: key })[key]).toEqual({
        enabled: true,
        source: "env",
      })
      expect(Flag.resolve({ entries: [document({ [key]: true })], channel: "latest" })[key]).toEqual({
        enabled: true,
        source: "config",
      })
      expect(Flag.resolve({ entries: [document({ [key]: false })], channel: "dev" })[key]).toEqual({
        enabled: false,
        source: "config",
      })
      expect(Flag.resolve({ entries: [], channel: "dev", overrides: `-${key}` })[key]).toEqual({
        enabled: false,
        source: "env",
      })
      expect(Flag.resolve({ entries: [document({ [key]: false })], channel: "latest", overrides: "all" })[key]).toEqual(
        { enabled: true, source: "env" },
      )
      expect(Flag.resolve({ entries: [document({ all_flags: true })], channel: "latest" })[key]).toEqual({
        enabled: true,
        source: "config",
      })
    },
  )

  test("config overrides the default and OPENCODE_FLAGS overrides config", () => {
    const entries = [document({ full_codemode: true, machines: false })]
    const flags = Flag.resolve({ entries, channel: "dev", overrides: " media_blob , -full_codemode,unknown_flag" })
    expect(
      [flags.full_codemode, flags.machines, flags.media_blob, flags.artifacts].map((flag) => [
        flag.enabled,
        flag.source,
      ]),
    ).toEqual([
      [false, "env"],
      [false, "config"],
      [true, "env"],
      [true, "default"],
    ])
  })

  test("reads each experimental flag from the highest-priority document that sets that key", () => {
    const flags = Flag.resolve({
      entries: [
        document({ full_codemode: true, machines: false, artifacts: true }),
        document({ subagent_depth: 2, todo: true, artifacts: false }),
        document({}),
        document(),
      ],
      channel: "latest",
    })
    expect(flags.full_codemode).toEqual({ enabled: true, source: "config" })
    expect(flags.machines).toEqual({ enabled: false, source: "config" })
    expect(flags.todo).toEqual({ enabled: true, source: "config" })
    expect(flags.artifacts).toEqual({ enabled: false, source: "config" })
    expect(flags.media_blob).toEqual({ enabled: false, source: "default" })

    const dev = Flag.resolve({
      entries: [document({ machines: false }), document({ todo: true })],
      channel: "dev",
    })
    expect(dev.machines).toEqual({ enabled: false, source: "config" })
    expect(dev.todo).toEqual({ enabled: true, source: "config" })
  })

  test("OPENCODE_FLAGS=all turns every flag on, and a -key in the same list still wins", () => {
    const entries = [document({ media_blob: false })]
    expect(Flag.resolve({ entries, channel: "latest", overrides: "all" })).toEqual(
      every({ enabled: true, source: "env" }),
    )
    expect(Flag.resolve({ entries: [], channel: "latest", overrides: " -media_blob , all, " })).toEqual({
      ...every({ enabled: true, source: "env" }),
      media_blob: { enabled: false, source: "env" },
    })
    expect(Flag.resolve({ entries, channel: "latest", overrides: "-all" })).toEqual(
      Flag.resolve({ entries, channel: "latest" }),
    )
  })

  test("experimental.all_flags turns every flag on below OPENCODE_FLAGS and below a per-flag setting", () => {
    const entries = [document({ all_flags: true, media_blob: false })]
    expect(Flag.resolve({ entries, channel: "latest", overrides: "-artifacts" })).toEqual({
      ...every({ enabled: true, source: "config" }),
      media_blob: { enabled: false, source: "config" },
      artifacts: { enabled: false, source: "env" },
    })
  })

  test("experimental.all_flags: false is not a kill switch, and all_flags in OPENCODE_FLAGS does nothing", () => {
    expect(Flag.resolve({ entries: [document({ all_flags: false })], channel: "dev" })).toEqual(
      every({ enabled: true, source: "default" }),
    )
    expect(Flag.resolve({ entries: [], channel: "latest", overrides: "all_flags" })).toEqual(
      Flag.resolve({ entries: [], channel: "latest" }),
    )
  })

  test("a global all_flags survives a project experimental block, and a project all_flags: false stops it", () => {
    const global = document({ all_flags: true })
    expect(
      Flag.resolve({ entries: [global, document({ subagent_depth: 2, full_codemode: false })], channel: "latest" }),
    ).toEqual({ ...every({ enabled: true, source: "config" }), full_codemode: { enabled: false, source: "config" } })
    expect(Flag.resolve({ entries: [global, document({ all_flags: false })], channel: "latest" })).toEqual(
      every({ enabled: false, source: "default" }),
    )
    expect(
      Flag.resolve({ entries: [document({ full_codemode: false }), document({ all_flags: true })], channel: "latest" }),
    ).toEqual({ ...every({ enabled: true, source: "config" }), full_codemode: { enabled: false, source: "config" } })
  })
})

const configLayer = Config.testLayer([document({ artifacts: true })])
const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Flag.node, Bus.node]), [
    Config.node.replace(configLayer),
    App.node.replace(App.layer({ channel: "latest" })),
  ]).pipe(Layer.provideMerge(configLayer), Layer.provide(Layer.succeed(Flag.Overrides, "media_blob"))),
)

describe("Flag.enabled", () => {
  it.effect("publishes only enabled-state flips, batching keys and refreshing sources on no-op edits", () =>
    Effect.gen(function* () {
      const config = yield* Config.Test
      const bus = yield* Bus.Service
      const flags = yield* Flag.Service
      const changes: ReadonlySet<Flag.Key>[] = []
      yield* flags.changes().pipe(
        Stream.runForEach((keys) => Effect.sync(() => changes.push(keys))),
        Effect.forkScoped({ startImmediately: true }),
      )
      expect(flags.current().artifacts.enabled).toBe(true)
      yield* config.setEntries([document({ artifacts: true, machines: false, subagent_depth: 2 })])
      yield* bus.publish(Event.Updated, {})
      yield* drain
      expect(changes).toEqual([])
      expect(flags.current().machines).toEqual({ enabled: false, source: "config" })

      yield* config.setEntries([document({ artifacts: false, machines: true })])
      yield* bus.publish(Event.Updated, {})
      yield* drain
      expect(changes).toEqual([new Set(["artifacts", "machines"])])
      expect(flags.current().machines.enabled).toBe(true)
      yield* bus.publish(Event.Updated, {})
      yield* drain
      expect(changes).toHaveLength(1)
    }),
  )

  it.effect("reads the Config, channel and OPENCODE_FLAGS in scope and follows config updates", () =>
    Effect.gen(function* () {
      const config = yield* Config.Test
      const bus = yield* Bus.Service
      expect(yield* Flag.enabled("artifacts")).toBe(true)
      expect(yield* Flag.enabled("media_blob")).toBe(true)
      expect(yield* Flag.enabled("machines")).toBe(false)
      expect((yield* Flag.all).media_blob).toEqual({ enabled: true, source: "env" })

      yield* config.setEntries([document({ artifacts: false, machines: true })])
      yield* bus.publish(Event.Updated, {})
      yield* drain
      expect(yield* Flag.enabled("artifacts")).toBe(false)
      expect(yield* Flag.enabled("machines")).toBe(true)
    }),
  )
})
