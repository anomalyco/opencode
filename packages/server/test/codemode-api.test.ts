import { expect } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { CodeModeApi } from "@opencode/core/codemode/api"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Tool } from "@opencode/core/tool"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { Context, Effect, Layer, Schema } from "effect"
import { HttpEffect, HttpRouter, HttpServer } from "effect/http"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { noToolCalls } from "../../core/test/lib/tool"
import { Option } from "effect"
import type { HttpServerRequest } from "effect/http"
import { authorizedRequest } from "../src/middleware/authorization"
import { createRoutes } from "../src/routes"

it.live("sends Code Mode opencode:// requests to the server's own router with the server's credential", () =>
  Effect.gen(function* () {
    const root = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-codemode-api-")))
    const directory = path.join(root.path, "project")
    yield* Effect.promise(() => fs.mkdir(directory))
    const app = yield* Layer.build(
      createRoutes({
        app: { version: "test-version" },
        database: { path: ":memory:" },
        config: { project: false, directory: root.path },
        models: { fetch: false },
        fs: { filewatcher: false },
        password: "secret",
      }).pipe(Layer.provide(HttpServer.layerServices)),
    )
    const handler = Context.get(app, HttpRouter.HttpRouter).asHttpEffect().pipe(HttpEffect.toWebHandlerWith(app))
    expect((yield* Effect.promise(() => handler(new Request("http://opencode.local/api/info")))).status).toBe(401)

    const created = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/session", {
          method: "POST",
          headers: { "content-type": "application/json", authorization: `Basic ${btoa("opencode:secret")}` },
          // opencode:// asks under opencode_api, so denying shell and webfetch still lets it through.
          body: JSON.stringify({
            location: { directory },
            permissions: [
              { action: "*", resource: "*", effect: "allow" },
              { action: "shell", resource: "*", effect: "deny" },
              { action: "webfetch", resource: "*", effect: "deny" },
            ],
          }),
        }),
      ).then((response) => response.json()),
    )
    const parent = Schema.decodeUnknownSync(Schema.Struct({ data: Session.Info }))(created).data
    const locations = Context.get(app, LocationServiceMap.Service)
    const result = yield* Effect.gen(function* () {
      const permission = yield* Permission.Service
      const api = Context.make(CodeModeApi.Service, Context.get(app, CodeModeApi.Service)).pipe(
        Context.add(Location.Service, yield* Location.Service),
      )
      return yield* CodeModeTool.create({
        inventory: { tools: new Map() },
        mode: CodeModeTool.plain,
        executeTool: () => Effect.die("The program calls no tools."),
        permission,
        api,
      }).execute(
        {
          code: `const info = await (await fetch("opencode:///api/info")).json()
            const location = await (await fetch("opencode:///api/location")).json()
            const child = await (await fetch("opencode:///api/session", {
              method: "POST",
              body: JSON.stringify({ title: "child", parentID: sessionID }),
            })).json()
            return [info.version, location.directory, child.data.title, child.data.parentID]`,
        },
        {
          sessionID: parent.id,
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.create(),
          id: Tool.CallID.make("call_opencode_api"),
          progress: () => Effect.void,
          tool: noToolCalls,
        },
      )
    }).pipe(Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory) }))))

    expect(result.output.error, result.output.output).toBeUndefined()
    expect(JSON.parse(result.output.output)).toEqual(["test-version", directory, "child", parent.id])

    // Denying opencode_api blocks opencode:// through the real Permission.Service.
    const deniedCreated = yield* Effect.promise(() =>
      handler(
        new Request("http://opencode.local/api/session", {
          method: "POST",
          headers: { "content-type": "application/json", authorization: `Basic ${btoa("opencode:secret")}` },
          body: JSON.stringify({
            location: { directory },
            permissions: [
              { action: "*", resource: "*", effect: "allow" },
              { action: "opencode_api", resource: "*", effect: "deny" },
            ],
          }),
        }),
      ).then((response) => response.json()),
    )
    const deniedSession = Schema.decodeUnknownSync(Schema.Struct({ data: Session.Info }))(deniedCreated).data
    const deniedResult = yield* Effect.gen(function* () {
      const permission = yield* Permission.Service
      const api = Context.make(CodeModeApi.Service, Context.get(app, CodeModeApi.Service)).pipe(
        Context.add(Location.Service, yield* Location.Service),
      )
      return yield* CodeModeTool.create({
        inventory: { tools: new Map() },
        mode: CodeModeTool.plain,
        executeTool: () => Effect.die("The program calls no tools."),
        permission,
        api,
      }).execute(
        { code: 'try { await fetch("opencode:///api/info"); return "sent" } catch (e) { return e.message }' },
        {
          sessionID: deniedSession.id,
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.create(),
          id: Tool.CallID.make("call_opencode_api_denied"),
          progress: () => Effect.void,
          tool: noToolCalls,
        },
      )
    }).pipe(Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(directory) }))))
    expect(deniedResult.output.output).toContain("Permission denied: opencode_api")

    // The router-level gate blocks disallowed routes and normalization bypasses for internal callers only.
    const internal = Context.get(app, CodeModeApi.Service)
    const blocked = [
      ["GET", "/api/credential"],
      ["POST", "/api/pair"],
      ["POST", "/api/experimental/generate"],
      ["GET", "/openapi.json"],
      ["GET", "/api/credential;foo"],
      ["GET", "/api//credential"],
      ["GET", "/api/credential/"],
      ["GET", "/api/CREDENTIAL"],
      ["GET", "/api/%63redential"],
      ["HEAD", "/api/credential"],
      ["HEAD", "/api/info"],
      ["GET", "/api/SESSION"],
      ["GET", "/api/session/ACTIVE"],
      ["GET", "/api/vcs/STATUS"],
    ] as const
    for (const [method, target] of blocked) {
      const response = yield* internal.fetch(new Request(`http://opencode.local${target}`, { method }))
      expect(response.status, `${method} ${target}`).toBe(403)
    }
    expect((yield* internal.fetch(new Request("http://opencode.local/api/info", { method: "OPTIONS" }))).status).toBe(
      404,
    )
    expect((yield* internal.fetch(new Request(`http://opencode.local/api/session/${parent.id}`))).status).toBe(200)
    // `??auth_token=` is key `?auth_token` (matching URL.searchParams), so it must not override the injected credential.
    expect((yield* internal.fetch(new Request("http://opencode.local/api/info??auth_token=bad"))).status).toBe(200)
    expect(
      (yield* Effect.promise(() =>
        handler(new Request(`http://opencode.local/api/info??auth_token=${btoa("opencode:secret")}`)),
      )).status,
    ).toBe(401)
    // A `?auth_token=` inside a `#` fragment must not be parsed as a query parameter by direct callers.
    expect(
      yield* authorizedRequest(
        { url: `/api/info#?auth_token=${btoa("opencode:secret")}`, headers: {} } as HttpServerRequest.HttpServerRequest,
        { username: "opencode", password: Option.some("secret") },
      ),
    ).toBe(false)
    // A pre-aborted signal passed directly to CodeModeApi.Service.fetch rejects with AbortError instead of dispatching.
    const aborted = yield* internal
      .fetch(new Request("http://opencode.local/api/info", { signal: AbortSignal.abort() }))
      .pipe(Effect.exit)
    expect(aborted._tag).toBe("Failure")

    // External HTTP callers remain unrestricted.
    const authHeader = { authorization: `Basic ${btoa("opencode:secret")}` }
    expect(
      (yield* Effect.promise(() =>
        handler(new Request("http://opencode.local/api/credential", { headers: authHeader })),
      )).status,
    ).toBe(200)
    expect(
      (yield* Effect.promise(() => handler(new Request("http://opencode.local/api/INFO", { headers: authHeader }))))
        .status,
    ).toBe(200)
  }),
)
