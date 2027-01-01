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

it.live("gates automation secrets behind agent_automations and supports write-only CRUD", () =>
  Effect.gen(function* () {
    const dir = (yield* tmpdirScoped("opencode-secret-api-")).path
    const global = path.join(dir, "global")
    const projectDir = path.join(dir, "project")
    yield* Effect.promise(() => Promise.all([global, projectDir].map((item) => fs.mkdir(item, { recursive: true }))))

    const handler = yield* ServerFetch.make({
      app: { version: "1.0.0", channel: "latest" },
      database: { path: ":memory:" },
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
      await expect(api.experimental.secret.list({ projectID })).rejects.toMatchObject({ _tag: "ForbiddenError" })
      await expect(
        api.experimental.secret.set({ name: "SSH_PASSWORD", value: globalValue, scope: "global" }),
      ).rejects.toMatchObject({ _tag: "ForbiddenError" })

      await api.experimental.config.update({ experimental: { agent_automations: true } })
      const createdGlobal = await api.experimental.secret.set({
        name: "SSH_PASSWORD",
        value: globalValue,
        scope: "global",
      })
      expect(createdGlobal.name).toBe("SSH_PASSWORD")
      expect(createdGlobal.scope).toBe("global")
      expect(JSON.stringify(createdGlobal)).not.toContain(globalValue)

      const createdProject = await api.experimental.secret.set({
        name: "SSH_PASSWORD",
        value: projectValue,
        scope: "project",
        projectID,
      })
      expect(createdProject.scope).toBe("project")
      expect(createdProject.projectID).toBe(projectID)
      expect(JSON.stringify(createdProject)).not.toContain(projectValue)

      const rotated = await api.experimental.secret.set({
        name: "SSH_PASSWORD",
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

      await api.experimental.secret.remove({ name: "SSH_PASSWORD", scope: "project", projectID })
      const afterDelete = await api.experimental.secret.list({ projectID })
      expect(afterDelete).toHaveLength(1)
      expect(afterDelete[0]?.scope).toBe("global")

      await expect(
        api.experimental.secret.set({ name: "MISSING_PROJECT_KEY", value: "some_value", scope: "project" }),
      ).rejects.toMatchObject({ _tag: "InvalidRequestError" })

      await api.experimental.config.update({ experimental: { agent_automations: false } })
      await expect(api.experimental.secret.list({ projectID })).rejects.toMatchObject({ _tag: "ForbiddenError" })
    })
  }),
)
