import { expect } from "bun:test"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { Integration } from "@opencode/schema/integration"
import { Context, Effect, Schema } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { eventually } from "../../core/test/lib/eventually"
import { serveRoutes } from "./fixture/routes"

for (const mode of ["code", "auto"] as const) {
  it.live(`reports a rejected Promise OAuth ${mode} callback to the client`, () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("opencode-integration-oauth-")
      const routes = yield* serveRoutes({
        database: { path: ":memory:" },
        models: { fetch: false },
        fs: { filewatcher: false },
        config: { directory: tmp.path, project: false },
      })
      const callback = Promise.withResolvers<never>()
      const sdk = Context.get(routes.context, SdkPlugins.Service)
      yield* sdk.register(
        PluginPromise.fromPromise({
          id: "test-oauth",
          async setup(ctx) {
            await ctx.integration.transform((editor) =>
              editor.method.update({
                integrationID: "test-oauth",
                method: { id: "login", type: "oauth", label: "Test OAuth" },
                authorize: async () => {
                  const details = { url: "https://example.com/authorize", instructions: "Sign in" }
                  if (mode === "auto") return { ...details, mode, callback: callback.promise }
                  return {
                    ...details,
                    mode,
                    callback: async (code) => {
                      expect(code).toBe("wrong-code")
                      throw new Error("Invalid authorization code")
                    },
                  }
                },
              }),
            )
          },
        }),
      )
      yield* routes.pluginsLoaded(tmp.path)

      const base = "/api/integration/test-oauth/connect/oauth"
      const request = (route: string, body?: unknown) =>
        Effect.promise((signal) => {
          const url = new URL(route, "http://opencode.local")
          url.searchParams.set("location[directory]", tmp.path)
          if (body === undefined) return routes.fetch(url, { signal })
          return routes.fetch(url, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(body),
            signal,
          })
        })
      const connected = yield* request(base, { methodID: "login" })
      expect(connected.status).toBe(200)
      const attempt = Schema.decodeUnknownSync(Schema.Struct({ data: Integration.Attempt }))(
        yield* Effect.promise(() => connected.json()),
      ).data
      expect(attempt.mode).toBe(mode)
      const route = `${base}/${attempt.attemptID}`

      if (mode === "code") {
        const completed = yield* request(`${route}/complete`, { code: "wrong-code" })
        expect({ status: completed.status, body: yield* Effect.promise(() => completed.json()) }).toEqual({
          status: 400,
          body: {
            _tag: "InvalidRequestError",
            kind: "integration_authorization",
            message: "Invalid authorization code",
          },
        })
        return
      }

      callback.reject(new Error("Browser authorization rejected"))
      const status = yield* eventually(
        Effect.gen(function* () {
          const response = yield* request(route)
          expect(response.status).toBe(200)
          return Schema.decodeUnknownSync(Schema.Struct({ data: Integration.AttemptStatus }))(
            yield* Effect.promise(() => response.json()),
          ).data
        }),
        (status) => status.status !== "pending",
      )
      expect(status).toMatchObject({ status: "failed", message: "Browser authorization rejected" })
    }),
  )
}
