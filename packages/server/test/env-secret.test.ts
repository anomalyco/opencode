import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode } from "@opencode/client"
import { Effect } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const client = (handler: (request: Request) => Promise<Response>) =>
  OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign((input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)), {
      preconnect: fetch.preconnect,
    }),
  })

it.live("creates, rotates, lists write-only metadata, and removes env secrets over HTTP", () =>
  Effect.gen(function* () {
    const dir = (yield* tmpdirScoped("opencode-secret-api-")).path
    const global = path.join(dir, "global")
    const projectDir = path.join(dir, "project")
    yield* Effect.promise(() => Promise.all([global, projectDir].map((item) => fs.mkdir(item, { recursive: true }))))

    const handler = yield* ServerFetch.make({
      app: { version: "test" },
      database: { path: path.join(dir, "opencode.db") },
      config: { directory: global, project: false, claude: false },
      models: { fetch: false },
      fs: { filewatcher: false },
    })
    const api = client(handler)

    const location = yield* Effect.promise(() => api.location.get({ location: { directory: projectDir } }))
    const projectID = location.project.id

    const globalValue = "sk_global_top_secret_1234"
    const projectValue = "sk_project_top_secret_5678"
    const rotatedValue = "sk_project_rotated_9999"

    yield* Effect.promise(async () => {
      const createdGlobal = await api.experimental.secret.set({
        name: "ELEVENLABS_API_KEY",
        value: globalValue,
        scope: "global",
      })
      expect(createdGlobal.name).toBe("ELEVENLABS_API_KEY")
      expect(createdGlobal.scope).toBe("global")
      expect(JSON.stringify(createdGlobal)).not.toContain(globalValue)

      const createdProject = await api.experimental.secret.set({
        name: "ELEVENLABS_API_KEY",
        value: projectValue,
        scope: "project",
        projectID,
      })
      expect(createdProject.scope).toBe("project")
      expect(createdProject.projectID).toBe(projectID)
      expect(JSON.stringify(createdProject)).not.toContain(projectValue)

      const rotated = await api.experimental.secret.set({
        name: "ELEVENLABS_API_KEY",
        value: rotatedValue,
        scope: "project",
        projectID,
      })
      expect(rotated.id).toBe(createdProject.id)
      expect(JSON.stringify(rotated)).not.toContain(rotatedValue)

      const listed = await api.experimental.secret.list({ projectID })
      expect(listed).toHaveLength(2)
      const serialized = JSON.stringify(listed)
      expect(serialized).not.toContain(globalValue)
      expect(serialized).not.toContain(projectValue)
      expect(serialized).not.toContain(rotatedValue)

      await api.experimental.secret.remove({
        name: "ELEVENLABS_API_KEY",
        scope: "project",
        projectID,
      })
      const afterDelete = await api.experimental.secret.list({ projectID })
      expect(afterDelete).toHaveLength(1)
      expect(afterDelete[0]?.scope).toBe("global")

      await expect(
        api.experimental.secret.set({
          name: "MISSING_PROJECT_KEY",
          value: "some_value",
          scope: "project",
        }),
      ).rejects.toMatchObject({ _tag: "InvalidRequestError" })
    })
  }),
)
