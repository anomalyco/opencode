import { expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Context, Effect } from "effect"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"
import { tmpdirScoped } from "../fixture/tmpdir"

const it = testEffect(PluginTestLayer)

it.effect("lists other model types for plugins only when they ask for them", () =>
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const plugins = yield* Plugin.Service
    const catalog = yield* Provider.Service
    yield* agents.transform((editor) => editor.update(Agent.ID.make("build"), () => {}))
    const host = yield* PluginHost.make(plugins, "test")
    const imageID = Model.ID.make("meta/muse-spark-1.1")
    yield* catalog.transform((editor) => {
      editor.models.update(Provider.ID.make("test"), imageID, (model) => {
        model.type = "image"
      })
    })
    const ids = (models: readonly Model.Info[]) => models.map((model) => model.id)

    const chat = ids((yield* host.model.list()).data)
    expect(chat).not.toContain(imageID)
    expect(ids((yield* host.model.list({ types: [] })).data)).toEqual(chat)
    expect(ids((yield* host.model.list({ types: ["image"] })).data)).toEqual([imageID])
    expect(ids((yield* host.model.list({ types: ["chat", "image"] })).data)).toEqual([...chat, imageID])
  }),
)

it.effect("reads agents and models in the requested location", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const location = yield* Location.Service
    const locations = yield* LocationServiceMap.Service
    const host = yield* PluginHost.make(plugins, "test")
    const other = AbsolutePath.make((yield* tmpdirScoped()).path)
    const requested = { location: { directory: other } }
    const agentID = Agent.ID.make("other-agent")
    const providerID = Provider.ID.make("other")
    const modelID = Model.ID.make("other-model")
    const context = yield* locations.contextEffect(Location.Ref.make({ directory: other }))
    yield* Context.get(context, Agent.Service).transform((editor) => editor.update(agentID, () => {}))
    yield* Context.get(context, Provider.Service).transform((editor) =>
      editor.models.update(providerID, modelID, () => {}),
    )
    yield* Context.get(context, Model.Service).transform((editor) => editor.default.set(providerID, modelID))
    const ids = (items: readonly { readonly id: string }[]) => items.map((item) => item.id)

    const models = yield* host.model.list(requested)
    expect(models.location.directory).toBe(other)
    expect(ids(models.data)).toContain(modelID)
    const fallback = yield* host.model.default(requested)
    expect(fallback.location.directory).toBe(other)
    expect(fallback.data?.id).toBe(modelID)
    expect(ids((yield* host.agent.list(requested)).data)).toContain(agentID)
    expect((yield* host.agent.get({ ...requested, agentID })).data.id).toBe(agentID)

    const own = yield* host.model.list()
    expect(own.location.directory).toBe(location.directory)
    expect(ids(own.data)).not.toContain(modelID)
    expect((yield* host.model.default()).data?.id).not.toBe(modelID)
    expect(ids((yield* host.agent.list()).data)).not.toContain(agentID)
  }),
)
