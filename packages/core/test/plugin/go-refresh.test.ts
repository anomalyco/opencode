import { describe, expect } from "bun:test"
import { Context, Duration, Effect, Layer } from "effect"
import { HttpClient, type HttpClientRequest, HttpClientResponse } from "effect/http"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instance } from "@opencode/core/instance"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Plugin } from "@opencode/core/plugin"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { UsageLimits } from "@opencode/core/usage-limits"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { AbsolutePath } from "@opencode/core/schema"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Database } from "../../src/database/database"
import { tempGlobalLayer } from "../fixture/global"
import { makeLocationServiceMap } from "../fixture/location-service-map"
import { offlineModels } from "../fixture/models"
import { tmpdirScoped } from "../fixture/tmpdir"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Database.node, Credential.node]), [Global.node.replace(tempGlobalLayer)]),
)

const goUsage = {
  usage: {
    rolling: { status: "ok", percent: 1, resetsAt: "2026-10-24T17:00:00.000Z" },
    weekly: { status: "ok", percent: 2, resetsAt: "2026-10-24T17:00:00.000Z" },
    monthly: { status: "ok", percent: 3, resetsAt: "2026-10-24T17:00:00.000Z" },
  },
}

describe("Go activation in a location", () => {
  it.live("reloads the Console config when usage limits report Go the cached config predates", () =>
    Effect.gen(function* () {
      const directory = yield* tmpdirScoped()
      const state = { configs: 0 }
      const console = HttpClient.make((request: HttpClientRequest.HttpClientRequest) =>
        Effect.sync(() => {
          const path = new URL(request.url).pathname
          // The config stays as it was before the subscription, as Console can take a moment to list Go.
          if (path === "/api/v2/config") {
            state.configs++
            return HttpClientResponse.fromWeb(request, Response.json({ providers: {} }))
          }
          if (path === "/zen/go/v1/usage") return HttpClientResponse.fromWeb(request, Response.json(goUsage))
          if (path === "/api/policies/current-budgets")
            return HttpClientResponse.fromWeb(request, Response.json([]))
          return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
        }),
      )
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("opencode"),
        value: Credential.Key.make({
          type: "key",
          key: "secret",
          metadata: { server: "https://console.test", orgID: "wrk_go" },
        }),
      })

      // The real instance graph: the supervisor activates the OpenCode plugin and usage limits read Console, so a
      // registration in one and a request from the other only meet if both resolve the same ProviderRefresh service.
      const instances = yield* makeLocationServiceMap(
        (ref) => Instance.layer(ref, { discovery: false, replacements: bindings }),
        { idleTimeToLive: Duration.infinity },
      )
      const bindings: LayerNode.Replacements = [
        Credential.node.replace(Layer.succeed(Credential.Service, credentials)),
        Global.node.replace(tempGlobalLayer),
        Instance.node.replace(
          Layer.succeed(Instance.Service, {
            provide: () => () => Effect.die("Instance.provide is unused in this test"),
          }),
        ),
        LocationServiceMap.node.replace(Layer.succeed(LocationServiceMap.Service, instances)),
        offlineModels,
        Watcher.node.replace(Watcher.configured({ enabled: false })),
        httpClient.replace(Layer.succeed(HttpClient.HttpClient, console)),
      ]

      yield* Effect.gen(function* () {
        const context = yield* instances.contextEffect(Location.Ref.make({ directory: AbsolutePath.make(directory.path) }))
        yield* Context.get(context, Plugin.Service).awaitActivation
        expect(state.configs).toBe(1)

        yield* Context.get(context, UsageLimits.Service).get()
        yield* eventually(
          Effect.sync(() => state.configs),
          (count) => count === 2,
        )
        expect(state.configs).toBe(2)
      }).pipe(Effect.scoped)
    }),
  )
})
