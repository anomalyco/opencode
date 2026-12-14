import { expect } from "bun:test"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { serveRoutes } from "./fixture/routes"

it.live("removing a credential on a freshly started server revokes it with its sign-in method", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-credential-remove-")
    const revoked: string[] = []
    const gitlab = yield* Effect.acquireRelease(
      Effect.sync(() =>
        Bun.serve({
          port: 0,
          async fetch(request) {
            if (new URL(request.url).pathname === "/oauth/revoke") revoked.push(await request.text())
            return Response.json({})
          },
        }),
      ),
      (server) => Effect.promise(() => server.stop(true)),
    )
    const server = yield* serveRoutes({
      password: "secret",
      database: { path: ":memory:" },
      models: { fetch: false },
      fs: { filewatcher: false },
      config: { directory: tmp.path, project: false },
    })
    const request = (method: "POST" | "DELETE", route: string, body?: unknown) =>
      Effect.promise(() =>
        server.fetch(`http://opencode.local${route}`, {
          method,
          headers: {
            authorization: `Basic ${btoa("opencode:secret")}`,
            ...(body === undefined ? {} : { "content-type": "application/json" }),
          },
          body: body === undefined ? undefined : JSON.stringify(body),
        }),
      )

    // No request has loaded the global config Location's plugins yet, as on a fresh standalone server.
    const created = yield* request("POST", "/api/credential", {
      id: "cred_gitlab_revoke",
      integrationID: "gitlab",
      label: "gitlab",
      value: {
        type: "oauth",
        methodID: "pkce",
        refresh: "refresh-token",
        access: "access-token",
        expires: 4102444800000,
        metadata: { instanceUrl: gitlab.url.origin },
      },
    })
    expect(created.status).toBe(200)
    const removed = yield* request("DELETE", "/api/credential/cred_gitlab_revoke")
    expect(removed.status).toBe(204)
    expect(revoked).toHaveLength(1)
    expect(new URLSearchParams(revoked[0]).get("token")).toBe("refresh-token")
  }),
)
