import { expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Integration } from "@opencode/core/integration"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { WebSearch } from "@opencode/core/websearch"
import { Skill } from "@opencode/schema/skill"
import type { Plugin as PluginDefinition } from "@opencode/plugin/effect"
import { Context, Effect } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const agentID = Agent.ID.make("other-agent")
const providerID = Provider.ID.make("other-provider")
const modelID = Model.ID.make("other-model")
const integrationID = Integration.ID.make("other-integration")
const methodID = Integration.MethodID.make("other-method")
const searchID = WebSearch.ID.make("other-search")

type Input = { readonly location?: { readonly directory: string } }
type Read = (
  host: PluginDefinition.Context,
  input: Input,
) => Effect.Effect<{ readonly location: { readonly directory: string }; readonly data: unknown }, unknown>

// Each read names something registered only in the other Location, when its service can hold one.
const reads: Record<string, { readonly read: Read; readonly includes?: string }> = {
  "agent.list": { read: (host, input) => host.agent.list(input), includes: agentID },
  "agent.get": { read: (host, input) => host.agent.get({ ...input, agentID }), includes: agentID },
  "command.list": { read: (host, input) => host.command.list(input), includes: "other-command" },
  "integration.list": { read: (host, input) => host.integration.list(input), includes: integrationID },
  "integration.get": {
    read: (host, input) => host.integration.get({ ...input, integrationID }),
    includes: integrationID,
  },
  "mcp.list": { read: (host, input) => host.mcp.list(input) },
  "model.list": { read: (host, input) => host.model.list(input), includes: modelID },
  "model.default": { read: (host, input) => host.model.default(input), includes: modelID },
  "plugin.list": { read: (host, input) => host.plugin.list(input) },
  "provider.list": { read: (host, input) => host.provider.list(input), includes: providerID },
  "provider.get": { read: (host, input) => host.provider.get({ ...input, providerID }), includes: providerID },
  "reference.list": { read: (host, input) => host.reference.list(input), includes: "other-reference" },
  "skill.list": { read: (host, input) => host.skill.list(input), includes: "other-skill" },
  "vcs.get": { read: (host, input) => host.vcs.get(input), includes: "other-branch" },
  "vcs.base": { read: (host, input) => host.vcs.base(input), includes: "other-base" },
  "vcs.branch.list": { read: (host, input) => host.vcs.branch.list(input), includes: "other-branch" },
  "vcs.status": { read: (host, input) => host.vcs.status(input), includes: "other-file" },
  "vcs.diff": { read: (host, input) => host.vcs.diff({ ...input, mode: "working" }), includes: "other-file" },
  "websearch.providers": { read: (host, input) => host.websearch.providers(input), includes: searchID },
  "websearch.query": {
    read: (host, input) => host.websearch.query({ ...input, query: "q", providerID: searchID }),
    includes: "other-result",
  },
}

const setup = Effect.gen(function* () {
  const plugins = yield* Plugin.Service
  const location = yield* Location.Service
  const locations = yield* LocationServiceMap.Service
  const directory = AbsolutePath.make((yield* tmpdirScoped()).path)
  const context = yield* locations.contextEffect(Location.Ref.make({ directory }))
  return {
    host: yield* PluginHost.make(plugins, "test"),
    other: yield* PluginHost.make(Context.get(context, Plugin.Service), "test").pipe(Effect.provide(context)),
    own: location.directory,
    requested: { location: { directory } },
  }
})

it.effect("reads from the requested location", () =>
  Effect.gen(function* () {
    const { host, other, own, requested } = yield* setup
    yield* other.agent.transform((editor) => editor.update(agentID, () => {}))
    yield* other.provider.transform((editor) => editor.models.update(providerID, modelID, () => {}))
    yield* other.model.transform((editor) => editor.default.set(providerID, modelID))
    yield* other.command.transform((editor) => editor.add({ name: "other-command", execute: () => Effect.void }))
    yield* other.integration.transform((editor) => editor.update(integrationID, () => {}))
    yield* other.reference.transform((editor) =>
      editor.add("other-reference", { type: "local", path: requested.location.directory }),
    )
    yield* other.skill.transform((editor) =>
      editor.add({
        id: Skill.ID.make("other-skill"),
        name: Skill.Name.make("other-skill"),
        path: requested.location.directory,
        content: "",
      }),
    )
    yield* other.vcs.transform((editor) => {
      editor.add({
        id: "other-vcs",
        name: "Other",
        info: () => Effect.succeed({ branch: { current: "other-branch" } }),
        base: () => Effect.succeed({ name: "other-base", ref: "other-base", source: "default" }),
        branches: () => Effect.succeed(["other-branch"]),
        status: () => Effect.succeed([{ file: "other-file", additions: 1, deletions: 0, status: "added" }]),
        diff: () => Effect.succeed([{ file: "other-file", patch: "", additions: 1, deletions: 0, status: "added" }]),
      })
      editor.default.set("other-vcs")
    })
    yield* other.websearch.transform((editor) =>
      editor.add({
        id: searchID,
        name: "Other",
        execute: () => Effect.succeed([{ title: "other-result", url: "https://example.com", time: {} }]),
      }),
    )

    for (const [name, { read, includes }] of Object.entries(reads)) {
      const result = yield* read(host, requested)
      expect({ name, directory: result.location.directory }).toEqual({ name, directory: requested.location.directory })
      if (includes) expect(JSON.stringify(result.data), name).toContain(includes)

      // Without a location, the read stays in the plugin's own, where none of these exist.
      const current = yield* read(host, {}).pipe(Effect.option)
      if (current._tag === "None") continue
      expect({ name, directory: current.value.location.directory }).toEqual({ name, directory: own })
      if (includes) expect(JSON.stringify(current.value.data) ?? "", name).not.toContain(includes)
    }
  }),
)

it.effect("connects integrations in the requested location", () =>
  Effect.gen(function* () {
    const { host, other, requested } = yield* setup
    yield* other.integration.transform((editor) => {
      editor.update(integrationID, () => {})
      editor.method.update({ integrationID, method: { type: "key" } })
      editor.method.update({
        integrationID,
        method: { id: methodID, type: "oauth", label: "OAuth" },
        authorize: () =>
          Effect.succeed({
            mode: "code",
            url: "https://example.com/authorize",
            instructions: "",
            callback: () =>
              Effect.succeed({ type: "oauth", methodID, access: "access", refresh: "refresh", expires: 0 }),
          }),
      })
    })
    const input = { ...requested, integrationID }
    const connections = other.integration.get({ integrationID }).pipe(Effect.map((item) => item.data.connections))

    yield* host.integration.connect.key({ ...input, key: "secret" })
    expect(yield* connections).toHaveLength(1)

    const connect = host.integration.oauth.connect({ ...input, methodID })
    const cancelled = { ...input, attemptID: (yield* connect).data.attemptID }
    expect((yield* host.integration.oauth.status(cancelled)).data.status).toBe("pending")
    expect(yield* host.integration.oauth.status({ ...cancelled, location: undefined }).pipe(Effect.isFailure)).toBe(
      true,
    )
    yield* host.integration.oauth.cancel(cancelled)
    expect(yield* host.integration.oauth.status(cancelled).pipe(Effect.isFailure)).toBe(true)

    const completed = { ...input, attemptID: (yield* connect).data.attemptID }
    yield* host.integration.oauth.complete({ ...completed, code: "code" })
    expect((yield* host.integration.oauth.status(completed)).data.status).toBe("complete")
    expect(yield* connections).toHaveLength(2)
  }),
)
