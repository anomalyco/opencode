import { expect, test } from "bun:test"
import { makeMemoryDriver } from "@opencode/core/environment/index"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { Effect } from "effect"
import { makeDurableObjectStorage } from "../../core/test/fixture/durable-object-storage"
import { OpenCodeWorkerd } from "../src/workerd"
import { OpenCodeWorkerd as OpenCodeWorkerdEffect } from "../src/effect/workerd"

const authorization = { authorization: `Basic ${btoa("opencode:secret")}` }
const info = (headers?: Record<string, string>) => new Request("http://opencode.local/api/info", { headers })
const crossSite = (origin: string) => ({ "sec-fetch-site": "cross-site", "sec-fetch-mode": "cors", origin })

function recordingDriver() {
  const memory = makeMemoryDriver()
  const calls: string[] = []
  const driver = WorkspaceDriver.make({
    create: (input) => Effect.sync(() => (calls.push(`create ${input.workspaceID}`), { binding: { ok: true } })),
    connect: () => Effect.succeed(memory),
    suspendForIdle: (input) => Effect.sync(() => void calls.push(`suspend ${input.workspaceID}`)),
    destroy: (input) => Effect.sync(() => void calls.push(`destroy ${input.workspaceID}`)),
  })
  return { driver, calls }
}

test("OpenCodeWorkerd serves the API behind its password and site checks", async () => {
  await using opencode = await OpenCodeWorkerd.create({
    storage: makeDurableObjectStorage(),
    password: "secret",
    app: { version: "sdk-workerd" },
    config: { experimental: { devices: true } },
    models: { fetch: false },
  })

  expect((await opencode.fetch(info())).status).toBe(401)
  const served = await opencode.fetch(info(authorization))
  expect(served.status).toBe(200)
  expect(await served.json()).toMatchObject({ version: "sdk-workerd" })
  expect((await opencode.fetch(info({ ...authorization, ...crossSite("https://evil.example") }))).status).toBe(403)
  // The in-process client carries the password itself.
  expect(await opencode.server.info()).toMatchObject({ version: "sdk-workerd" })

  await opencode.alarm()
})

test("Effect OpenCodeWorkerd serves fetch behind its password, CORS origins, and workspaceProviders", async () => {
  const { driver, calls } = recordingDriver()
  await Effect.runPromise(
    Effect.gen(function* () {
      const opencode = yield* OpenCodeWorkerdEffect.create({
        storage: makeDurableObjectStorage(),
        password: "secret",
        cors: ["https://app.example"],
        config: { experimental: { devices: true } },
        models: { fetch: false },
        workspaceProviders: { sandbox: driver },
      })
      const fetch = (request: Request) => Effect.promise(() => opencode.fetch(request))
      expect((yield* fetch(info())).status).toBe(401)
      const allowed = yield* fetch(info({ ...authorization, ...crossSite("https://app.example") }))
      expect(allowed.status).toBe(200)
      expect(allowed.headers.get("access-control-allow-origin")).toBe("https://app.example")
      expect((yield* fetch(info({ ...authorization, ...crossSite("https://evil.example") }))).status).toBe(403)
      expect((yield* opencode.server.info()).version).toBeString()

      const created = yield* opencode.workspace.create({ provider: "sandbox" })
      expect((yield* opencode.workspace.provision({ workspaceID: created })).id).toBe(created)
      const attached = yield* opencode.workspace.attach({
        provider: "sandbox",
        binding: { url: "wss://sandbox.example" },
      })
      expect(yield* opencode.workspace.suspendIdle()).toEqual([])
      yield* opencode.alarm
      expect(yield* opencode.workspace.destroy({ workspaceID: attached })).toMatchObject({ destroyed: true })
      expect(calls).toEqual([`create ${created}`, `destroy ${attached}`])
    }).pipe(Effect.scoped),
  )
})
