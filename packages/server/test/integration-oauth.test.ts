import { expect } from "bun:test"
import { Integration } from "@opencode/core/integration"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Location } from "@opencode/schema/location"
import { AbsolutePath } from "@opencode/schema/schema"
import { Context, Effect, Exit, Scope } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"

it.live(
  "answers an OAuth attempt's status after its integration's registration goes away",
  () =>
    Effect.gen(function* () {
      const tmp = yield* tmpdirScoped("opencode-integration-oauth-")
      const server = yield* serveRoutes({
        password: "secret",
        database: { path: ":memory:" },
        models: { fetch: false },
        fs: { filewatcher: false },
        config: { directory: tmp.path, project: false },
      })
      const location = Context.get(server.context, LocationServiceMap.Service).get(
        Location.Ref.make({ directory: AbsolutePath.make(tmp.path) }),
      )
      const integrationID = Integration.ID.make("fixture")
      const methodID = Integration.MethodID.make("browser")
      const registration = yield* Scope.make()
      const released = { value: false }
      yield* Effect.gen(function* () {
        const integrations = yield* Integration.Service
        yield* integrations
          .transform((editor) =>
            editor.method.update({
              integrationID,
              method: { id: methodID, type: "oauth", label: "Browser" },
              authorize: () =>
                Effect.addFinalizer(() => Effect.sync(() => (released.value = true))).pipe(
                  Effect.as({
                    mode: "auto" as const,
                    url: "https://example.com/authorize",
                    instructions: "Sign in",
                    callback: Effect.never,
                  }),
                ),
            }),
          )
          .pipe(Scope.provide(registration))
      }).pipe(Effect.provide(location))
      const request = (method: "GET" | "POST" | "DELETE", route: string, body?: unknown) =>
        Effect.promise(async () => {
          const url = new URL(route, "http://opencode.local")
          url.searchParams.set("location[directory]", tmp.path)
          const response = await server.fetch(url, {
            method,
            headers: {
              authorization: `Basic ${btoa("opencode:secret")}`,
              ...(body === undefined ? {} : { "content-type": "application/json" }),
            },
            body: body === undefined ? undefined : JSON.stringify(body),
          })
          return { status: response.status, body: response.status === 204 ? undefined : await response.json() }
        })

      const attempt = yield* request("POST", "/api/integration/fixture/connect/oauth", { methodID })
      expect(attempt.status).toBe(200)
      const route = `/api/integration/fixture/connect/oauth/${attempt.body.data.attemptID}`

      // Plugin reloads replace registrations while the attempt keeps its callback listener.
      yield* Scope.close(registration, Exit.void)
      const status = yield* request("GET", route)
      expect(status.status).toBe(200)
      expect(status.body.data.status).toBe("pending")
      expect(released.value).toBe(false)

      expect((yield* request("DELETE", route)).status).toBe(204)
      expect(released.value).toBe(true)
      expect((yield* request("GET", route)).body).toMatchObject({ _tag: "IntegrationAttemptNotFoundError" })
    }),
  // Run alone, this test pays the process's cold load of the Location graph.
  30_000,
)
